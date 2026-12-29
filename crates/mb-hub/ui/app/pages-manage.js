/* Management forms: storage, devices, sources, policies, schedules,
   notifications, account, API tokens, users and the vault. Every form calls
   /api/v1; nothing here keeps state the hub does not have. */
(function () {
  'use strict';
  var R = window.React, h = R.createElement, F = R.Fragment, MB = window.MB, A = window.MBApp;
  var api = A.api;
  function post(path, body) { return api(path, { method: 'POST', body: body || {} }); }
  function put(path, body) { return api(path, { method: 'PUT', body: body }); }
  function del(path) { return api(path, { method: 'DELETE' }); }
  function num(v, dflt) { var n = parseInt(v, 10); return isNaN(n) ? dflt : n; }

  /* ------------------------------------------------------------ storage kinds */
  /* [field, label, placeholder, type?] — the same fields as the hub's Spec. */
  var KINDS = [
    { kind: 'local_path', title: 'Folder on this machine', help: 'An internal disk, or a share the operating system already mounts. The directory must exist.', fields: [['path', 'Directory', '/srv/backup']] },
    { kind: 'nfs', title: 'NFS share', help: 'Mounted only while a job runs (soft mount: a dead server fails the job instead of hanging it). Needs nfs-common on the hub.', fields: [['server', 'Server', 'nas.lan'], ['export', 'Export', '/srv/backup'], ['path', 'Folder inside the export (optional)', 'magpiebox'], ['options', 'Extra mount options (optional)', 'vers=4.2']] },
    { kind: 'smb', title: 'SMB / Windows share', help: 'Mounted only while a job runs. Needs cifs-utils on the hub.', fields: [['server', 'Server', 'nas.lan'], ['share', 'Share', 'backup'], ['username', 'User (empty: guest)', ''], ['domain', 'Domain (optional)', ''], ['path', 'Folder inside the share (optional)', 'magpiebox'], ['options', 'Extra mount options (optional)', 'vers=3.1.1']], secret: 'Password' },
    { kind: 'sftp', title: 'SFTP (SSH)', help: 'MagpieBox creates an SSH key for this connection and shows its public key for the server’s ~/.ssh/authorized_keys. You then confirm the server’s host key fingerprint.', fields: [['host', 'Host', 'backup.example.org'], ['port', 'Port', '22', 'number'], ['user', 'User', 'magpiebox'], ['path', 'Directory (relative: below the user’s home)', 'backups']], secret: 'Private key (optional; empty: MagpieBox creates one)', multiline: true },
    { kind: 'rest', title: 'restic rest-server', help: 'Choose append-only if the server runs with --append-only: MagpieBox then never deletes there, and old snapshots are removed by the server’s admin.', fields: [['url', 'URL', 'https://backup.lan:8000'], ['username', 'User (optional)', ''], ['ca_pem', 'Private CA certificate, PEM (optional)', '', 'multiline'], ['append_only', 'Append-only server', '', 'bool']], secret: 'Password' },
    { kind: 's3', title: 'S3 or S3-compatible', help: 'Amazon S3, MinIO, Wasabi, Cloudflare R2 and others. Use a key that can only reach this bucket.', fields: [['endpoint', 'Endpoint', 's3.amazonaws.com'], ['bucket', 'Bucket', 'magpiebox-backups'], ['prefix', 'Prefix (optional)', 'site1'], ['region', 'Region (optional)', 'eu-west-1'], ['access_key_id', 'Access key ID', '']], secret: 'Secret access key' },
    { kind: 'b2', title: 'Backblaze B2', help: 'Use an application key restricted to this bucket.', fields: [['bucket', 'Bucket', 'magpiebox-backups'], ['prefix', 'Prefix (optional)', ''], ['account_id', 'Key ID', '']], secret: 'Application key' },
    { kind: 'azure', title: 'Azure Blob Storage', help: 'Use a storage account key.', fields: [['account_name', 'Storage account', 'mbbackups'], ['container', 'Container', 'backups'], ['prefix', 'Prefix (optional)', '']], secret: 'Account key' },
    { kind: 'gcs', title: 'Google Cloud Storage', help: 'Paste the JSON key of a service account that can use this bucket.', fields: [['project_id', 'Project ID', ''], ['bucket', 'Bucket', 'magpiebox-backups'], ['prefix', 'Prefix (optional)', '']], secret: 'Service-account JSON key', multiline: true },
    { kind: 'webdav', title: 'Nextcloud, ownCloud or WebDAV', blurb: 'Any WebDAV server; use an app password.', help: 'Nextcloud URL: https://cloud.example/remote.php/dav/files/USER/ . Use an app password (Settings → Security), not your login password.', fields: [['url', 'WebDAV URL', 'https://cloud.example/remote.php/dav/files/me/'], ['vendor', 'Server', '', [['nextcloud', 'Nextcloud'], ['owncloud', 'ownCloud'], ['other', 'Other WebDAV']]], ['user', 'User', ''], ['path', 'Folder (optional)', 'Backups']], secret: 'App password' },
    { kind: 'gdrive', title: 'Google Drive', help: 'On any computer with a browser and rclone, run: rclone authorize "drive" — sign in, then paste the token it prints.', fields: [['path', 'Folder (optional)', 'MagpieBox'], ['root_folder_id', 'Root folder ID (optional)', '']], secret: 'Token from rclone authorize', multiline: true },
    { kind: 'onedrive', title: 'OneDrive', help: 'On any computer with a browser and rclone, run: rclone authorize "onedrive" and paste the token. Drive ID and type come from rclone config on that computer, or OneDrive’s settings.', fields: [['drive_id', 'Drive ID', ''], ['drive_type', 'Drive type', '', [['personal', 'Personal'], ['business', 'Business'], ['documentLibrary', 'SharePoint document library']]], ['path', 'Folder (optional)', 'MagpieBox']], secret: 'Token from rclone authorize', multiline: true },
    { kind: 'rclone', title: 'Other rclone remote', help: 'Paste one section of an rclone config ([name] and its lines), made with rclone config on any computer.', fields: [['path', 'Folder (optional)', '']], secret: 'rclone config section', multiline: true }
  ];
  var GROUPS = [['Network and local', ['local_path', 'nfs', 'smb', 'sftp', 'rest']], ['Object storage', ['s3', 'b2', 'azure', 'gcs']], ['Cloud drives', ['webdav', 'gdrive', 'onedrive', 'rclone']]];
  function kindOf(k) { return KINDS.filter(function (x) { return x.kind === k; })[0]; }
  function specFrom(k, v) {
    var spec = { kind: k.kind };
    k.fields.forEach(function (f) {
      var x = v[f[0]];
      if (f[3] === 'bool') spec[f[0]] = !!x;
      else if (f[3] === 'number') spec[f[0]] = num(x, 22);
      else if (Array.isArray(f[3])) spec[f[0]] = x || f[3][0][0];
      else spec[f[0]] = (x || '').trim();
    });
    return spec;
  }
  /* How to find each value (shown by the "?" beside the label). */
  var FIELD_HELP = {
    'local_path.path': 'An absolute folder on the hub, e.g. /srv/backup or a share mounted through /etc/fstab. Folders below /srv, /mnt and /media work straight away; one elsewhere must first be allowed for the hub (see Troubleshooting in the guide). Run df -h on the hub to see its disks and mounts.',
    'nfs.server': 'The NAS’s host name or IP address, as in its web interface or your router’s list of devices.',
    'nfs.export': 'The exported folder. On the NAS, look under NFS shares; from the hub, showmount -e <server> lists the exports.',
    options: 'Extra mount options, comma separated. Leave empty unless the server needs something special (e.g. vers=4.2 for NFS, vers=3.0 for an old SMB server).',
    'smb.server': 'The file server’s host name or IP address (without \\\\).',
    'smb.share': 'The share’s name only: for \\\\nas\\backup that is backup. On Windows, Computer Management → Shared Folders lists them.',
    'smb.username': 'A user of the file server that may read the share (leave empty for a guest share).',
    'smb.domain': 'Only for domain accounts: the Windows domain (e.g. CORP). Leave empty for local NAS users.',
    'sftp.host': 'The SSH server’s host name or IP address. MagpieBox shows its host key fingerprint for you to confirm.',
    port: 'The SSH port, 22 unless the server was set up otherwise.',
    'sftp.user': 'The account MagpieBox logs in as. Its ~/.ssh/authorized_keys gets the key MagpieBox shows after saving.',
    'sftp.path': 'A folder relative to that user’s home, or absolute (starting with /).',
    endpoint: 'The S3 service’s host: s3.amazonaws.com for AWS, s3.<region>.wasabisys.com for Wasabi, <account>.r2.cloudflarestorage.com for R2, or your MinIO’s address.',
    bucket: 'The bucket’s name, as shown in the provider’s console.',
    prefix: 'A folder inside the bucket or container, so several things can share it. Optional.',
    region: 'The bucket’s region (e.g. eu-west-1), shown in the provider’s console. Leave empty if the provider does not use regions.',
    access_key_id: 'Make an access key in the provider’s console (AWS: IAM → Users → Security credentials). Give it access to this bucket only.',
    'b2.account_id': 'Backblaze → App Keys: the keyID of an application key restricted to this bucket.',
    'azure.account_name': 'The storage account’s name, as in the Azure portal’s Storage accounts list.',
    'azure.container': 'A blob container in that account (Storage account → Containers).',
    'gcs.project_id': 'Google Cloud console → the project picker shows the project ID (not its name).',
    'webdav.url': 'Nextcloud: Files → Settings (bottom left) shows the WebDAV address, https://<server>/remote.php/dav/files/<user>/.',
    'webdav.user': 'Your login name on the server.',
    'webdav.path': 'A folder inside your files to use. Optional.',
    'gdrive.path': 'A folder in the Drive. Optional.',
    'gdrive.root_folder_id': 'Only to start below a shared folder: open it in the browser; its ID is the last part of the address.',
    'onedrive.drive_id': 'On a computer with rclone: rclone config shows drive_id after you add OneDrive there.',
    'onedrive.drive_type': 'personal for a Microsoft account, business for Microsoft 365, documentLibrary for SharePoint.',
    'onedrive.path': 'A folder in the drive. Optional.',
    'rclone.path': 'A folder inside the remote. Optional.',
    'rest.url': 'The rest-server’s address, e.g. https://backup.lan:8000 (and the path if it serves several repositories).',
    'rest.username': 'Only when the server uses --htpasswd-file.',
    ca_pem: 'Only for a server whose certificate your own CA signed: paste that CA’s certificate (PEM).'
  };
  /* pick: (field) → a "Choose a folder…" button under that field. */
  function kindFields(k, form, pick) {
    return k.fields.map(function (f) {
      var help = FIELD_HELP[k.kind + '.' + f[0]] || FIELD_HELP[f[0]];
      if (f[3] === 'bool') return h(A.Check, { key: f[0], label: f[1], bind: form.check(f[0]), help: help });
      var field = h(A.Field, { key: f[0], label: f[1], placeholder: f[2], bind: form.bind(f[0]), help: help, options: Array.isArray(f[3]) ? f[3] : null, multiline: f[3] === 'multiline', type: f[3] === 'number' ? 'number' : 'text',
        hint: pick && PICK[k.kind] === f[0] ? h('button', { type: 'button', className: 'app-link-btn', onClick: function () { pick(f[0]); } }, h(MB.Icon, { name: 'folder', size: 13 }), ' Choose a folder…') : undefined });
      return field;
    });
  }

  /* The field holding the folder of the kinds whose folders are chosen
     in a dialog (the cloud drives have a Folder step of their own). */
  var PICK = { local_path: 'path', nfs: 'path', smb: 'path', sftp: 'path', s3: 'prefix', b2: 'prefix', azure: 'prefix', gcs: 'prefix' };

  /* Choose that folder: listed by the hub with the details as typed. */
  function PickFolderDialog(p) {
    var field = PICK[p.k.kind], typed = String(p.form.v[field] || '');
    /* From the top: the hub's folders, or an SFTP folder typed as /srv/…
       (otherwise SFTP starts in the user's home). */
    var local = p.k.kind === 'local_path' || (p.k.kind === 'sftp' && typed.charAt(0) === '/');
    var start = typed.replace(/^\/+|\/+$/g, '');
    var ps = R.useState(start), path = ps[0], setPath = ps[1];
    function list(rel) {
      var spec = specFrom(p.k, p.form.v);
      spec[field] = local ? '/' : '';
      return post('/destinations/browse', { spec: spec, secret: p.form.v.secret || null, path: rel, id: p.id || null });
    }
    var shown = (local ? '/' : '') + path;
    var hub = p.k.kind === 'local_path';
    return h(A.Dialog, { title: 'Choose a folder', icon: 'folder', width: 620, onClose: p.onClose,
      description: hub ? 'Folders on this hub.' : 'Folders on ' + (p.form.v.server || p.form.v.host || p.form.v.bucket || p.form.v.container || 'the storage') + ', read with the details you typed.',
      footer: h(F, null, h(MB.Button, { onClick: p.onClose }, 'Cancel'),
        h(MB.Button, { variant: 'primary', icon: 'check', disabled: hub && !path, onClick: function () { p.form.put(field, shown); p.onClose(); } }, 'Use this folder')) },
      h(FolderPicker, { list: list, path: path, onPath: setPath, rootIcon: hub ? 'server' : 'cloud', rootLabel: hub ? 'This hub' : local ? 'Top' : p.k.kind === 'sftp' ? 'Home' : 'Top',
        newNote: hub ? 'It does not exist yet: create it on the hub first (mkdir), or choose another.' : 'It does not exist yet: MagpieBox makes it with the first backup.' }),
      h('div', { className: 'app-picker-chosen' }, 'Data goes to: ', h('b', { className: 'mb-mono' }, shown || 'the top')));
  }

  /* Kinds whose folders the hub can list (rclone): their folder is picked
     in a step of its own after the connection test. */
  var BROWSE = { webdav: 1, gdrive: 1, onedrive: 1, rclone: 1 };
  function suggestName(k, v) {
    var host = '';
    try { host = v.url ? new URL(v.url).hostname : ''; } catch (e) { host = ''; }
    host = host || v.host || v.server || v.bucket || v.container || v.account_name || '';
    var base = { webdav: (v.vendor || 'nextcloud') === 'other' ? 'webdav' : (v.vendor || 'nextcloud'), local_path: 'folder', gdrive: 'google-drive', onedrive: 'onedrive', rclone: 'rclone' }[k.kind] || k.kind;
    var n = host ? base + '-' + host.split('.')[0] : base;
    return n.toLowerCase().replace(/[^a-z0-9-]+/g, '-').slice(0, 40);
  }

  /* The folder picker: open folders one level at a time; the open folder
     is where the data goes, and a new sub-folder can be named. `list`
     (path → {path, folders, exists}) lists another place than storage
     (a folder on the user's own USB disk). */
  function FolderPicker(p) {
    var path = p.path || '', parts = path ? path.split('/') : [];
    var ls = R.useState({ path: null, folders: p.top || null, error: null, busy: false }), list = ls[0], setList = ls[1];
    var nf = R.useState(''), newName = nf[0], setNewName = nf[1];
    R.useEffect(function () {
      if (path === '' && p.top) { setList({ path: '', folders: p.top, error: null, busy: false }); return; }
      var gone = false;
      setList(function (o) { return Object.assign({}, o, { busy: true, error: null }); });
      (p.list ? p.list(path) : post('/destinations/browse', { spec: p.spec, secret: p.secret || null, path: path, id: p.id || null })).then(function (r) {
        if (!gone) setList({ path: r.path, folders: r.folders, error: r.exists ? null : 'new', busy: false });
      }, function (e) { if (!gone) setList({ path: path, folders: [], error: e.message, busy: false }); });
      return function () { gone = true; };
    }, [path]);
    function open(rel) { p.onPath(rel); }
    function addNew() {
      var n = newName.trim().replace(/^\/+|\/+$/g, '');
      if (!n || /(^|\/)\.\.?(\/|$)/.test(n)) return;
      setNewName(''); p.onPath(path ? path + '/' + n : n);
    }
    var crumbs = [h('button', { key: 'root', type: 'button', className: 'app-crumb', onClick: function () { open(''); }, disabled: !path }, h(MB.Icon, { name: p.rootIcon || 'cloud', size: 13 }), ' ' + (p.rootLabel || 'Top'))];
    parts.forEach(function (c, i) {
      var rel = parts.slice(0, i + 1).join('/');
      crumbs.push(h('span', { key: 's' + i, className: 'mb-t3', 'aria-hidden': 'true' }, '/'));
      crumbs.push(h('button', { key: rel, type: 'button', className: 'app-crumb', onClick: function () { open(rel); }, disabled: i === parts.length - 1 }, c));
    });
    return h('div', { className: 'app-picker' },
      h('nav', { className: 'app-picker-path', 'aria-label': 'Folder' }, crumbs),
      list.busy ? h('div', { className: 'mb-t3 app-picker-note' }, 'Opening…')
        : list.error === 'new' ? h(MB.Alert, { tone: 'info', title: 'A new folder' }, p.newNote || 'It does not exist yet: MagpieBox makes it with the first backup.')
        : list.error ? h(MB.Alert, { tone: 'danger', title: 'Could not open this folder' }, list.error)
        : !list.folders || !list.folders.length ? h('div', { className: 'mb-t3 app-picker-note' }, 'No folders inside. The data goes straight here.')
        : h('ul', { className: 'app-picker-list' }, list.folders.map(function (f) {
          return h('li', { key: f }, h('button', { type: 'button', onClick: function () { open(path ? path + '/' + f : f); } }, h(MB.Icon, { name: 'box', size: 15 }), h('span', null, f), h(MB.Icon, { name: 'chevron-right', size: 14 })));
        })),
      h('div', { className: 'app-picker-new' },
        h(A.Field, { label: 'New folder inside this one (optional)', placeholder: 'e.g. MagpieBox', bind: { value: newName, onChange: function (e) { setNewName(e.target.value); } } }),
        h(MB.Button, { size: 'sm', icon: 'plus-circle', disabled: !newName.trim(), onClick: addNew }, 'Use a new folder')));
  }

  /* Try connection details before they are saved: a Test button, the
     result (connected, or what to change), and whether the details still
     match the last passing test. purpose: 'destination' or 'source'.
     id: a saved connection being edited (an empty secret means its
     stored one). */
  function useTrial(k, form, purpose, omitPath, id) {
    var tst = A.useAction(), ts = R.useState(null), test = ts[0], setTest = ts[1], sk = R.useState(false), skipped = sk[0], setSkipped = sk[1];
    function spec() { var sp = k ? specFrom(k, form.v) : null; if (sp && omitPath) sp.path = ''; return sp; }
    var key = k ? JSON.stringify([spec(), form.v.secret || '', purpose]) : '';
    var tested = !!test && test.key === key, passed = tested && test.r.ok;
    function run() {
      var at = key;
      setTest(null); setSkipped(false);
      tst.run(post('/destinations/test', { spec: spec(), secret: form.v.secret || null, purpose: purpose, id: id || null }).then(function (r) { setTest({ key: at, r: r }); }));
    }
    function reset() { setTest(null); setSkipped(false); tst.clear(); }
    function view() {
      var r = tested ? test.r : null;
      return h(F, null,
        h('div', { className: 'app-actions' },
          h(MB.Button, { variant: passed ? undefined : 'primary', icon: 'activity', disabled: tst.state.busy, onClick: run }, tst.state.busy ? 'Testing…' : test ? 'Test again' : 'Test connection'),
          !passed && !skipped ? h('button', { type: 'button', className: 'app-link-btn', onClick: function () { setSkipped(true); } }, 'Continue without testing') : null),
        h(A.ActionResult, { action: tst, failTitle: 'Could not test' }),
        r ? h(MB.Alert, { tone: r.ok ? 'good' : 'danger', title: r.ok ? 'Connected' : 'Not connected: change the details above and test again' },
          r.message,
          r.host_key_fingerprint ? h('div', { className: 'mb-mono app-fp' }, 'Host key: ', r.host_key_fingerprint) : null) : null,
        test && !tested ? h(MB.Alert, { tone: 'info', title: 'The details changed' }, 'Test the connection again before you continue.') : null,
        skipped ? h(MB.Alert, { tone: 'warning', title: 'Not tested' }, 'You can test it later on its page. Jobs that use it fail until it works.') : null);
    }
    return { spec: spec, tested: tested, passed: passed, skipped: skipped, result: tested ? test.r : null, reset: reset, view: view };
  }

  /* A Nextcloud or ownCloud address that cannot work, said before the test. */
  function davHint(k, v) {
    if (!k || k.kind !== 'webdav' || !(v.url || '').trim() || (v.vendor || 'nextcloud') === 'other') return null;
    if (/\/remote\.php\/dav\/files\/[^/]+/.test(v.url)) return null;
    return h(MB.Alert, { tone: 'warning', title: 'This does not look like a ' + (v.vendor === 'owncloud' ? 'ownCloud' : 'Nextcloud') + ' WebDAV address' },
      'It should end in /remote.php/dav/files/<your user>/ — Files → Settings (bottom left) shows it. For another WebDAV server, choose Other WebDAV as the server.');
  }

  /* The form values of a saved connection, for editing. */
  function formOf(d) {
    var st = d.settings || {}, k = kindOf(st.kind), v = { name: d.name || '', secret: '' };
    if (k) k.fields.forEach(function (f) { var x = st[f[0]]; v[f[0]] = f[3] === 'bool' ? !!x : x === undefined || x === null ? '' : String(x); });
    return v;
  }

  /* Sources that are not storage (owner 2026-11-09): storage is added
     under Disks & storage; Sources adds machines, database servers and
     hypervisors, and picks storage already added to back up from. */
  var OTHER = [
    ['hub', 'Folders on this hub', 'The hub’s own disks and the shares its system mounts. Nothing to set up.'],
    ['agent', 'Another machine', 'Install a small agent: it backs up that machine’s folders, and its VMs and containers when it is a hypervisor (Proxmox, KVM, Incus, LXD, Hyper-V, VirtualBox).'],
    ['database', 'A database server', 'PostgreSQL, MySQL/MariaDB, SQL Server, Oracle, MongoDB, Redis and more, backed up with their own tools.'],
    ['hypervisor', 'A hypervisor or virtualization server', 'Hyper-V over SSH, an XCP-ng pool or VMware ESXi/vCenter, reached through an agent (nothing installed on it).'],
    ['storage', 'Storage you already added', 'A NAS share, SFTP server, bucket or cloud drive from Disks & storage: back up the files on it.']
  ];
  var USB = ['usb', 'A USB disk', 'Plug it in: MagpieBox asks to register it. It stores backups and is kept offline on the shelf.'];
  /* Storage that backup jobs may read (not a rest-server or a linked
     hub's storage, which only hold backups). */
  function readable(d) { return d.class === 'online' && d.state !== 'retired' && ['rest', 'peer'].indexOf((d.settings || {}).kind || d.kind) < 0; }
  /* "It also stores backups": a reminder, not a refusal (owner 2026-11-09). */
  function alsoStores(d, extra) {
    return h(MB.Alert, { tone: 'info', title: A.destName(d) + ' also stores backups' }, (extra ? extra + ' ' : '') + 'That is fine: backups made from it leave MagpieBox’s own folders on it out, so backups are not backed up again. Its other files are.');
  }

  /* Add a location, or (p.d) change a storage location: kind, what it is
     used for, the details with a test that saves nothing, the folder,
     then the name; only then is it saved. A change has the same steps
     without the kind, and keeps the stored secret unless a new one is
     typed. Machines, database servers and hypervisors have their own
     connection step, tested before saving too. */
  function LocationWizard(p) {
    var d = p.d, editing = !!d, core = p.core, sourceMode = p.mode === 'source';
    var start = R.useMemo(function () { return d ? formOf(d) : { name: '' }; }, [d && d.id]);
    var kinds = sourceMode ? OTHER : [USB];
    var preset = p.preset && ((!sourceMode && kindOf(p.preset)) || kinds.some(function (o) { return o[0] === p.preset; })) ? p.preset : null;
    var ks = R.useState(d ? (d.settings || {}).kind : preset), kind = ks[0], setKind = ks[1], form = A.useForm(start), act = A.useAction();
    var ss = R.useState(0), step = ss[0], setStep = ss[1], ms = R.useState(null), made = ms[0], setMade = ms[1];
    var ns = R.useState(null), note = ns[0], setNote = ns[1];
    var pk = R.useState(null), picking = pk[0], setPicking = pk[1];
    var k = kind && !sourceMode ? kindOf(kind) : null, other = kind && !k ? kinds.filter(function (o) { return o[0] === kind; })[0] : null;
    var browse = k && BROWSE[k.kind];
    var v = form.v;
    var trial = useTrial(k, form, 'destination', browse, d && d.id), passed = trial.passed, skipped = trial.skipped;
    var title = editing ? 'Change ' + A.destName(d) : sourceMode ? 'Add a source' : 'Add storage';
    var back = editing ? ['#storage/' + d.id, A.destName(d)] : sourceMode ? ['#sources', 'Sources'] : ['#disks/online', 'Disks & storage'];
    if (!A.can('admin')) return h(MB.BentoGrid, null, h(MB.BentoCard, { span: 12, title: title, state: 'empty', stateTitle: 'Admins add and change ' + (sourceMode ? 'sources' : 'storage'), stateText: 'Ask an admin of this hub.' }));
    if (editing && !k) return h(MB.BentoGrid, null, h(MB.BentoCard, { span: 12, title: title, state: 'empty', stateTitle: 'Not changed here', stateText: 'Storage of a linked hub is changed on that hub; USB disks have their own page.' }));
    if (!editing && (!core || !core.data)) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: title }, A.cardState(core || {}))));
    var moved = editing && JSON.stringify(specFrom(k, v)) !== JSON.stringify(specFrom(k, start));
    var S = window.MBSources;
    function pick(id) {
      if (id === kind) return;
      setKind(id); setMade(id === 'hub' ? { kind: 'files', id: 'hub', name: 'This hub' } : null); setNote(null); trial.reset();
      form.replace({ name: '', path: BROWSE[id] ? '' : undefined });
    }
    /* Storage already added, picked to back up from: the hub answers with
       a reminder when it also stores backups. */
    function useStorage(x) {
      act.run(post('/destinations/' + encodeURIComponent(x.id) + '/use-as-source').then(function (r) {
        setNote(r.reminder || null); connected({ kind: 'storage', id: x.id, name: A.destName(x) });
      }));
    }
    function submit() {
      // New storage stores backups; Sources picks it to back up from.
      var body = { name: v.name.trim(), spec: specFrom(k, v), secret: v.secret || null };
      act.run((editing ? put('/destinations/' + d.id, body) : post('/destinations', body)).then(function (r) { if (core) core.reload(); location.hash = 'storage/' + r.id; }));
    }
    function go(i) {
      if (k && i === steps.length - 1 && !(v.name || '').trim()) form.put('name', suggestName(k, v));
      setStep(i);
    }
    function connected(x) { setMade(x); if (core) core.reload(); setStep(2); }
    var kindStep = { title: sourceMode ? 'Kind of source' : 'Kind of storage', summary: k ? k.title : other ? other[1] : null, ready: !!kind, why: sourceMode ? 'Pick a kind of source' : 'Pick a kind of storage',
      help: sourceMode ? 'A source is what backup jobs read: this hub, a machine with the agent, a database server, a hypervisor, or storage you added under Disks & storage. New storage is added there.'
        : 'Storage is where backups are kept: USB disks and online storage. To back up the files already on a storage location, pick it under Sources after adding it here.',
      render: function () {
        return h(F, null,
          h('div', { className: 'mb-eyebrow app-section-title' }, sourceMode ? 'What to back up' : 'Disks'),
          h('div', { className: 'app-kinds', role: 'group', 'aria-label': sourceMode ? 'Kinds of source' : 'Disks' }, kinds.map(function (o) {
            return h('button', { key: o[0], type: 'button', className: 'app-kind', 'aria-pressed': String(kind === o[0]), onClick: function () { pick(o[0]); } }, h('b', null, o[1]), h('small', null, o[2]));
          })),
          sourceMode ? null : GROUPS.map(function (g) {
            return h(F, { key: g[0] }, h('div', { className: 'mb-eyebrow app-section-title' }, g[0]),
              h('div', { className: 'app-kinds', role: 'group', 'aria-label': g[0] }, g[1].map(function (id) {
                var x = kindOf(id);
                return h('button', { key: id, type: 'button', className: 'app-kind', 'aria-pressed': String(kind === id), onClick: function () { pick(id); } }, h('b', null, x.title), h('small', null, x.blurb || (/^.*?\.(?=\s|$)/.exec(x.help) || [x.help])[0]));
              })));
          }));
      } };
    var steps = editing ? [] : [kindStep];

    if (other) {
      var role = other[0] === 'usb' ? 'Stores backups' : 'Backed up from';
      steps.push({ title: other[0] === 'usb' ? 'Plug it in' : other[0] === 'storage' ? 'Pick the storage' : 'Connect and test', summary: made ? made.name : null, ready: !!made || other[0] === 'usb',
        why: other[0] === 'storage' ? 'Pick the storage first' : 'Test and save the connection first',
        meta: role,
        render: function () {
          if (other[0] === 'storage') return h(PickStorage, { core: core, act: act, made: made, onPick: useStorage });
          if (other[0] === 'hub') return h('p', { className: 'mb-t2' }, 'Nothing to set up: MagpieBox on this hub reads its own folders (as root). Go on to see what it can reach.');
          if (other[0] === 'agent') return h(S.AgentConnect, { core: core, onDone: connected });
          if (other[0] === 'hypervisor') return h(S.HypervisorConnect, { core: core, onDone: connected });
          if (other[0] === 'database') return h(DatabaseDialog, { inline: true, agents: core.data['/agents'] || [], onDone: function (x) { connected({ kind: 'database', id: x.id, name: x.name }); } });
          return h(F, null, h('p', { className: 'mb-t2' }, 'Plug the disk into the hub. MagpieBox notices it, checks it and asks you to register it (a new disk is formatted only after you type its serial number). Registered disks store backups and wait on the shelf between backups.'),
            h('div', { className: 'app-actions' }, h(MB.Button, { variant: 'primary', icon: 'drive', href: '#plug' }, 'Open the plug-in assistant'), h(MB.Button, { href: '#disks' }, 'USB disks')));
        } });
      if (other[0] !== 'usb') {
        if (other[0] === 'hub' || other[0] === 'agent' || other[0] === 'storage') steps.push({ title: 'Look around', summary: made ? 'tested' : null, ready: !!made,
          help: 'The test reads the way backups will, and the folders show what MagpieBox can see. Check the permissions before you choose what to back up.',
          render: function () {
            return made ? h(F, null, note ? h(MB.Alert, { tone: 'info', title: 'A reminder' }, note) : null, h(S.TestPanel, { kind: made.kind, id: made.id, auto: true }),
              h('div', { className: 'mb-eyebrow' }, 'Folders it can see'), h(S.FileTree, { kind: made.kind, id: made.id })) : null;
          } });
        steps.push({ title: 'Done', ready: true,
          render: function () {
            return made ? h(F, null, h('p', { className: 'mb-t2' }, made.name + ' is a source now. Make backup jobs from it: each job chooses what to back up, where to store it, how often and how long to keep it.'),
              note ? h(MB.Alert, { tone: 'info', title: 'A reminder' }, note) : null,
              h('div', { className: 'app-actions' }, h(MB.Button, { variant: 'primary', icon: 'plus-circle', href: '#job-new/' + made.kind + '/' + encodeURIComponent(made.id) }, 'Make a backup job from it'), h(MB.Button, { href: '#sources' }, 'Back to sources'))) : null;
          } });
      }
      return h(A.Wizard, { title: title, icon: 'box', back: back, steps: steps, step: Math.min(step, steps.length - 1), onStep: setStep });
    }
    var fields = k ? { kind: k.kind, title: k.title, help: k.help, fields: k.fields.filter(function (f) { return !(browse && f[0] === 'path'); }) } : null;
    steps.push({ title: 'Connection', summary: passed ? 'tested · connected' : skipped ? 'not tested' : null, ready: passed || skipped, why: 'Test the connection first',
        meta: k ? k.title : null,
        render: function () {
          if (!k) return null;
          return h(F, null,
            h('p', { className: 'mb-t2' }, k.help),
            h('div', { className: 'app-grid2' }, kindFields(fields, form, PICK[k.kind] ? function (f) { setPicking(f); } : null)),
            picking ? h(PickFolderDialog, { k: k, form: form, id: d && d.id, onClose: function () { setPicking(null); } }) : null,
            k.secret ? h(A.Field, { label: k.secret, bind: form.bind('secret'), multiline: k.multiline, type: k.multiline ? undefined : 'password', hint: editing ? 'Leave it empty to keep the stored one. A new one replaces it; stored encrypted, never shown.' : 'Stored encrypted in the vault after you save, and never shown again.' }) : null,
            editing && k.kind === 'sftp' ? h('p', { className: 'mb-hint' }, 'A new host or port: confirm the server’s host key again on the location’s page after saving.') : null,
            davHint(k, v),
            moved && p.repos ? h(MB.Alert, { tone: 'warning', title: 'Its backups stay where they are' }, p.repos + ' backup job' + (p.repos === 1 ? ' keeps its' : 's keep their') + ' backups here. Only point it to the same data in its new place (a new address, a moved share); a different place starts the backups again from scratch.') : null,
            trial.view());
        } });
    if (browse) steps.push({ title: 'Folder', summary: v.path ? '/' + v.path : 'top folder', ready: true,
      meta: 'where MagpieBox keeps its data',
      render: function () {
        if (skipped && !passed) return h(F, null, h(MB.Alert, { tone: 'info', title: 'The folders cannot be listed without a working connection' }, 'Type a folder, or go back and test the connection.'), h(A.Field, { label: 'Folder (optional)', placeholder: 'Backups', bind: form.bind('path') }));
        return h(F, null,
          h('p', { className: 'mb-t2' }, 'Open the folder MagpieBox should use, or name a new one inside it. MagpieBox keeps its backups in a folder of its own there, so other files in it are left alone.' + (editing && d.use_from ? ' Backup jobs that back up from it start from this folder too.' : '')),
          h(FolderPicker, { spec: trial.spec(), secret: v.secret, id: d && d.id, top: passed ? trial.result.folders : null, path: v.path || '', onPath: function (x) { form.put('path', x); } }),
          h('div', { className: 'app-picker-chosen' }, 'Data goes to: ', h('b', { className: 'mb-mono' }, '/' + (v.path || ''))));
      } });
    steps.push({ title: editing ? 'Name and save' : 'Name and save', ready: !!(v.name || '').trim(),
      render: function () {
        var items = { Kind: k.title, Connection: passed ? 'tested, connected' : 'not tested' };
        if (browse) items.Folder = '/' + (v.path || '');
        if (editing && k.secret) items[k.secret.split(' (')[0]] = v.secret ? 'replaced' : 'kept';
        return h(F, null,
          h(A.Field, { label: 'Name', placeholder: 'e.g. nextcloud-office', bind: form.bind('name'), hint: 'Shown everywhere in MagpieBox.' }),
          h(A.Kv, { items: items }),
          h(A.ActionResult, { action: act }));
      } });
    var finish = h(MB.Button, { variant: 'primary', icon: 'check', disabled: act.state.busy || !(v.name || '').trim(), onClick: submit }, act.state.busy ? 'Saving…' : editing ? 'Save changes' : 'Save storage');
    return h(A.Wizard, { title: title, icon: 'cloud', back: back, steps: steps, step: Math.min(step, steps.length - 1), onStep: go, finish: finish });
  }
  /* Pick storage already added (Disks & storage) to back up from. */
  function PickStorage(p) {
    var list = ((p.core.data && p.core.data['/destinations']) || []).filter(readable), act = p.act;
    var fresh = list.filter(function (d) { return !d.use_from; }), already = list.filter(function (d) { return d.use_from; });
    if (p.made) return h('p', { className: 'mb-t2' }, p.made.name + ' is a source now. Go on to look around.');
    return h(F, null,
      !fresh.length ? h(MB.Alert, { tone: 'info', title: list.length ? 'Every storage location is a source already' : 'No storage yet' },
        'Add a NAS share, SFTP server, bucket or cloud drive under ', h('a', { href: '#storage-new' }, 'Disks & storage › Add storage'), ', then pick it here.')
        : h('ul', { className: 'app-pick-list' }, fresh.map(function (d) {
          var stores = d.repositories || 0;
          return h('li', { key: d.id },
            h('div', null, h('b', null, A.destName(d)), h('div', { className: 'mb-t3' }, A.kindLabel(d) + (d.location ? ' · ' + d.location : ''))),
            stores ? alsoStores(d, 'It keeps the backups of ' + stores + ' backup job' + (stores === 1 ? '' : 's') + '.') : null,
            h('div', { className: 'app-actions' }, h(MB.Button, { size: 'sm', variant: 'primary', icon: 'plus-circle', disabled: act.state.busy, onClick: function () { p.onPick(d); } }, 'Back up from ' + A.destName(d))));
        })),
      already.length ? h('p', { className: 'mb-hint' }, 'Already sources: ' + already.map(A.destName).join(', ') + '.') : null,
      h(A.ActionResult, { action: act }),
      h('p', { className: 'mb-hint' }, 'Storage that is not here yet: ', h('a', { href: '#storage-new' }, 'add it under Disks & storage'), ' first.'));
  }
  /* #source-new[/<kind>] (and the older #location-new): add a source.
     #storage-new[/<kind>]: add storage. A storage kind in an old
     #location-new link opens Add storage. */
  function SourceNew(p) { var id = p.route.id; return kindOf(id) ? h(StorageNew, p) : h(LocationWizard, { key: 's' + (id || ''), mode: 'source', core: p.core, preset: id }); }
  function StorageNew(p) { return h(LocationWizard, { key: 'd' + (p.route.id || ''), mode: 'storage', core: p.core, preset: p.route.id }); }
  window.MBPages['location-new'] = SourceNew;
  window.MBPages['source-new'] = SourceNew;
  window.MBPages['storage-new'] = StorageNew;
  /* #storage-edit/<id>: change a storage location. */
  window.MBPages['storage-edit'] = function StorageEdit(p) {
    var id = p.route.id, load = A.useLoad(['/destinations/' + id, '/repositories']);
    if (!load.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Change storage' }, A.cardState(load))));
    var x = load.data['/destinations/' + id], dd = x.destination || x;
    var d = Object.assign({}, dd, { settings: x.settings || dd.settings });
    var repos = (load.data['/repositories'] || []).filter(function (r) { return r.destination_id === id; }).length;
    return h(LocationWizard, { key: id, mode: 'storage', d: d, repos: repos, core: p.core });
  };

  /* Storage page: SFTP trust, secret, enable/disable, remove. */
  function StorageManage(p) {
    var d = p.d, s = d.settings || {}, act = A.useAction(), dlg = A.useDialog(), fp = A.useForm({ fingerprint: '' }), sec = A.useForm({ secret: '' });
    var k = kindOf(s.kind || d.kind), name = A.destName(d);
    function done(t) { return function (r) { p.reload(); return r; }; }
    var sftp = (s.kind || d.kind) === 'sftp';
    return h(F, null,
      h(A.ActionResult, { action: act }),
      sftp ? h('div', { className: 'app-form' },
        h('div', { className: 'mb-eyebrow' }, 'SSH key of this connection'),
        s.public_key ? h(F, null, h('p', { className: 'mb-t2' }, 'Add this line to ~/.ssh/authorized_keys of ', h('code', null, s.user || 'the user'), ' on ', h('code', null, s.host || 'the server'), '.'), h('div', { className: 'app-secret mb-mono' }, s.public_key)) : h('p', { className: 'mb-t3' }, 'This connection uses a private key you provided.'),
        h('div', { className: 'mb-eyebrow' }, 'Server host key'),
        s.host_key_fingerprint ? h('div', { className: 'app-secret mb-mono' }, s.host_key_fingerprint) : h('p', { className: 'mb-t3' }, 'Not scanned yet.'),
        s.host_key_confirmed ? h(MB.Badge, { kind: 'verify', state: 'verified', label: 'Host key confirmed' }) : A.can('admin') ? h(F, null,
          h('p', { className: 'mb-t2' }, 'Check it on the server (ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub) and type the fingerprint here. Jobs are refused until it is confirmed.'),
          h(A.Field, { label: 'Fingerprint you checked on the server', placeholder: 'SHA256:…', bind: fp.bind('fingerprint') }),
          h('div', { className: 'mb-row' }, h(MB.Button, { variant: 'primary', icon: 'shield-check', disabled: !fp.v.fingerprint.trim() || act.state.busy, onClick: function () { act.run(post('/destinations/' + d.id + '/host-key', { fingerprint: fp.v.fingerprint.trim() }).then(done()), 'Host key confirmed'); } }, 'Confirm host key'),
            h(MB.Button, { icon: 'refresh', onClick: function () { act.run(post('/destinations/' + d.id + '/rescan-host-key').then(done()), 'Scanned again'); } }, 'Scan again'))) : null) : null,
      A.can('admin') ? h('div', { className: 'app-actions' },
        k ? h(MB.Button, { icon: 'settings', href: '#storage-edit/' + d.id }, 'Change details') : null,
        k && k.secret ? h(MB.Button, { icon: 'key', onClick: function () { sec.replace({ secret: '' }); dlg.show('secret'); } }, 'Change ' + k.secret.split(' (')[0].toLowerCase()) : null,
        h(MB.Button, { icon: d.enabled ? 'minus-circle' : 'check', onClick: function () { act.run(post('/destinations/' + d.id + '/' + (d.enabled ? 'disable' : 'enable')).then(done()), d.enabled ? name + ' disabled' : name + ' enabled'); } }, d.enabled ? 'Disable' : 'Enable'),
        h(MB.Button, { variant: 'ghost', icon: 'trash', disabled: p.repos > 0, title: p.repos ? 'It holds backups: disable it instead' : undefined, onClick: function () { dlg.show('remove'); } }, 'Remove…')) : null,
      A.can('admin') && p.repos ? h('p', { className: 'mb-hint' }, 'It holds backups, so it can be disabled but not removed: its backups stay accounted for.') : null,
      dlg.open === 'secret' ? h(A.FormDialog, { title: 'Change ' + k.secret.split(' (')[0].toLowerCase(), icon: 'key', onClose: dlg.close, submitLabel: 'Save', onSubmit: function () { return put('/destinations/' + d.id + '/secret', { secret: sec.v.secret }); }, onDone: function () { dlg.close(); p.reload(); } },
        h(A.Field, { label: k.secret, bind: sec.bind('secret'), multiline: k.multiline, type: k.multiline ? undefined : 'password', hint: 'Replaces the stored one; stored encrypted, never shown.' })) : null,
      dlg.open === 'remove' ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Remove ' + name + '?', description: 'MagpieBox forgets this connection and deletes its stored secret. Data on the storage itself is not touched.',
        details: { Storage: name + ' · ' + A.kindLabel(d), Location: d.location || '—' },
        impact: 'Nothing is stored there yet. Backup jobs or schedules that still use it must be changed first.', confirmText: 'remove ' + name, actionLabel: 'Remove storage',
        onCancel: dlg.close, onConfirm: function () { dlg.close(); act.run(del('/destinations/' + d.id).then(function () { location.hash = 'disks'; })); } }) : null);
  }

  /* Disk page: quarantine release, lost/found, hardware change. */
  function DiskAdmin(p) {
    var d = p.d, act = A.useAction(), dlg = A.useDialog(), name = A.destName(d);
    if (!A.can('admin')) return null;
    function go(action, text) { act.run(post('/disks/' + d.id + '/' + action).then(function (r) { p.reload(); return r; }), text); }
    var hw = d.attached && d.attached.status === 'hardware_changed';
    var buttons = [];
    if (hw) buttons.push(h(MB.Button, { key: 'hw', icon: 'check', onClick: function () { dlg.show('hw'); } }, 'Accept new hardware…'));
    if (d.state === 'quarantine') buttons.push(h(MB.Button, { key: 'rel', icon: 'shield-check', onClick: function () { dlg.show('release'); } }, 'Release from quarantine…'));
    if (d.state !== 'retired' && d.state !== 'new' && d.state !== 'unknown_foreign') {
      if (p.repos > 0) buttons.push(h(MB.Button, { key: 'move', variant: 'ghost', icon: 'drive', onClick: function () { dlg.show('move'); } }, 'Move backups and retire…'));
      else buttons.push(h(MB.Button, { key: 'retire', variant: 'ghost', icon: 'trash', onClick: function () { dlg.show('retire'); } }, 'Retire…'));
    }
    if (d.state === 'lost') buttons.push(h(MB.Button, { key: 'found', icon: 'check', onClick: function () { go('found', name + ' found'); } }, 'Mark as found'));
    else if (d.state === 'on_shelf' || d.state === 'quarantine') buttons.push(h(MB.Button, { key: 'lost', variant: 'ghost', icon: 'help', onClick: function () { dlg.show('lost'); } }, 'Mark as lost…'));
    if (!buttons.length) return h(A.ActionResult, { action: act });
    return h(F, null, h(A.ActionResult, { action: act }), h('div', { className: 'app-actions' }, buttons),
      dlg.open === 'release' ? h(MB.ConfirmDialog, { icon: 'shield-check', title: 'Release ' + name + ' from quarantine?', description: 'Only after you found and fixed the cause (identity mismatch, SMART failure or failed check).', details: { Disk: name + ' · ' + (d.serial || ''), Reason: d.health_detail || '—' }, impact: 'MagpieBox writes to it again.', confirmText: 'release ' + name, actionLabel: 'Release', onCancel: dlg.close, onConfirm: function () { dlg.close(); go('release', name + ' released'); } }) : null,
      dlg.open === 'lost' ? h(MB.ConfirmDialog, { icon: 'help', title: 'Mark ' + name + ' as lost?', description: 'The planner stops asking for it. Its backups stay in the catalogue.', details: { Disk: name + ' · ' + (d.serial || '') }, impact: 'Sources with copies only on this disk lose that copy.', confirmText: 'lost ' + name, actionLabel: 'Mark lost', onCancel: dlg.close, onConfirm: function () { dlg.close(); go('mark-lost', name + ' marked lost'); } }) : null,
      dlg.open === 'move' ? h(window.MBAssure.ConsolidateDialog, { d: d, onClose: dlg.close }) : null,
      dlg.open === 'retire' ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Retire ' + name + '?', description: 'It holds no backups. A retired disk is no longer used or asked for.', details: { Disk: name + ' · ' + (d.serial || '') }, impact: 'MagpieBox stops using it.', confirmText: 'retire ' + name, actionLabel: 'Retire', onCancel: dlg.close, onConfirm: function () { dlg.close(); go('retire', name + ' retired'); } }) : null,
      dlg.open === 'hw' ? h(MB.ConfirmDialog, { icon: 'check', title: 'Accept new hardware for ' + name + '?', description: 'The disk was seen in a different enclosure or with a different identity detail.', details: { Disk: name, Change: (d.attached && d.attached.detail) || '—' }, impact: 'Only accept if you moved this disk yourself.', confirmText: name, actionLabel: 'Accept', onCancel: dlg.close, onConfirm: function () { dlg.close(); act.run(post('/disks/' + d.id + '/confirm-hardware').then(function () { p.reload(); }), 'Hardware accepted'); } }) : null);
  }

  /* ------------------------------------------------------------ devices and allow-rules */
  function ruleText(r) {
    if (r.kind === 'any_usb') return 'Any USB disk';
    if (r.kind === 'usb_port') return 'USB port ' + r.port;
    if (r.kind === 'usb_model') return 'Enclosure model ' + r.vendor_id + ':' + r.product_id;
    return JSON.stringify(r);
  }
  window.MBPages.devices = function Devices(p) {
    var load = A.useLoad(['/devices', '/allow-rules']), act = A.useAction(), dlg = A.useDialog(), admin = A.can('admin'), rescan = A.useRescan(load.reload);
    if (!load.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Devices' }, A.cardState(load))));
    var devs = load.data['/devices'] || [], rules = load.data['/allow-rules'] || [];
    function add(rule, text) { act.run(post('/allow-rules', rule).then(load.reload), text); }
    var tone = { new: 'new', foreign: 'attention', ready: 'connected', formatting: 'writing', quarantined: 'quarantined', not_allowed: 'offline', ejected: 'offline', hardware_changed: 'attention', error: 'failed', ignored: 'retired' };
    return h(MB.BentoGrid, null,
      p && p.embedded ? null : h('div', { className: 'mb-span-12 app-back' }, h('a', { href: '#disks/devices' }, '← Disks & storage')),
      h(MB.BentoCard, { span: 12, icon: 'shield', title: 'Allow-rules', meta: 'MagpieBox only ever touches USB disks a rule allows',
        actions: admin && !rules.some(function (r) { return r.rule.kind === 'any_usb'; }) ? h(MB.Button, { size: 'sm', icon: 'plus-circle', onClick: function () { dlg.show('any'); } }, 'Allow any USB disk…') : null },
        h(A.ActionResult, { action: act }),
        h(A.Table, { cols: ['Rule', 'Added', 'By', ''], empty: 'No rules: no USB disk can be used yet. Allow a port or an enclosure model from the device list below.', rows: rules.map(function (r) {
          return h('tr', { key: r.id }, h('td', null, h('b', null, ruleText(r.rule))), h('td', { className: 'mb-mono' }, A.date(r.created_at)), h('td', null, r.created_by),
            h('td', { className: 'r' }, admin ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', onClick: function () { act.run(del('/allow-rules/' + r.id).then(load.reload), 'Rule removed'); } }, 'Remove') : null));
        }) })),
      h(MB.BentoCard, { span: 12, flush: true, icon: 'drive', title: 'Devices on this hub', meta: devs.length + ' · live', actions: rescan.button },
        rescan.result ? h('div', { className: 'app-pad' }, rescan.result) : null,
        h(A.Table, { cols: ['Device', 'Model / serial', 'Size', 'USB', 'Status', ''], rows: devs.map(function (x) {
          var dv = x.device || {}, usb = dv.usb;
          return h('tr', { key: x.key },
            h('td', { className: 'mb-mono' }, dv.devnode || dv.name),
            h('td', null, dv.model || '—', h('div', { className: 'mb-mono mb-t3' }, dv.serial || '')),
            h('td', { className: 'mb-mono' }, A.bytes(dv.size_bytes)),
            h('td', { className: 'mb-mono' }, usb ? (dv.usb_port || '—') + '\n' + (dv.usb_vendor_id || '') + ':' + (dv.usb_product_id || '') : 'not USB'),
            h('td', null, h(MB.Badge, { kind: 'disk', state: tone[x.status] || 'offline', label: (x.status || '').replace(/_/g, ' ') }), x.reason ? h('div', { className: 'mb-t3' }, x.reason) : null, x.disk_id ? h('div', null, h('a', { href: '#disk/' + x.disk_id }, 'Open disk')) : null),
            h('td', { className: 'r' }, admin && usb && x.status === 'not_allowed' ? h('div', { className: 'mb-row' },
              dv.usb_port ? h(MB.Button, { size: 'sm', onClick: function () { add({ kind: 'usb_port', port: dv.usb_port }, 'Port allowed'); } }, 'Allow this port') : null,
              dv.usb_vendor_id ? h(MB.Button, { size: 'sm', onClick: function () { add({ kind: 'usb_model', vendor_id: dv.usb_vendor_id, product_id: dv.usb_product_id }, 'Enclosure model allowed'); } }, 'Allow this model') : null) : null));
        }) })),
      dlg.open === 'any' ? h(MB.ConfirmDialog, { icon: 'shield', title: 'Allow any USB disk?', description: 'Every USB disk plugged into this hub becomes a candidate. Blank disks still need your approval before formatting; disks with data are never touched without typing ERASE.', details: { Rule: 'any USB disk' }, impact: 'Prefer a port or enclosure rule on shared machines.', confirmText: 'allow any usb', actionLabel: 'Allow', onCancel: dlg.close, onConfirm: function () { dlg.close(); add({ kind: 'any_usb' }, 'Any USB disk allowed'); } }) : null);
  };

  /* ------------------------------------------------------------ sources */
  /* What an agent's host can back up: its VMs and containers (pick some,
     or all of a platform) and its file systems (added as folders). */
  var MODES = { snapshot: 'Live (snapshot) — keeps running', suspend: 'Suspend briefly (Proxmox; VirtualBox and Hyper-V save its state)', stop: 'Shut down, back up, start again' };
  var LABEL = { proxmox: 'Proxmox VE', libvirt: 'KVM / libvirt', incus: 'Incus', lxd: 'LXD', xcpng: 'XCP-ng', virtualbox: 'VirtualBox', hyperv: 'Hyper-V', vmware: 'VMware' };
  /* A hypervisor connection in words: "Hyper-V host hv1", "XCP-ng pool p". */
  function hvWord(x) { return x.kind === 'hyperv' ? 'Hyper-V host' : x.kind === 'vmware' ? 'VMware host' : 'XCP-ng pool'; }
  function hvType(x) { return x.kind === 'hyperv' ? 'Hyper-V (SSH)' : x.kind === 'vmware' ? (/^ssh:\/\//.test(x.url) ? 'VMware ESXi (SSH)' : 'VMware (vSphere API)') : 'XCP-ng (XAPI)'; }
  function GuestPicker(p) {
    var pool = p.hypervisor, path = pool ? '/hypervisors/' + pool.id + '/inventory' : '/agents/' + p.agentId + '/inventory';
    var load = A.useLoad([path]), act = A.useAction(), form = p.form, v = form.v;
    var inv = load.data && load.data[path] && load.data[path].inventory;
    if (!inv) return h('div', { className: 'app-form' }, load.state === 'error' ? h(MB.Alert, { tone: 'warning', title: pool ? 'Could not list the ' + hvWord(pool) : 'Could not ask the agent' }, load.error.message) : h('p', { className: 'mb-t3' }, pool ? 'Listing the VMs on ' + pool.name + '…' : 'Asking the agent what is on its host…'));
    var platforms = [];
    inv.guests.forEach(function (g) { if (platforms.indexOf(g.platform) < 0) platforms.push(g.platform); });
    var plat = pool ? pool.kind : platforms.indexOf(v.platform) >= 0 ? v.platform : platforms[0];
    if (p.onPlatform) p.onPlatform(plat);
    var list = inv.guests.filter(function (g) { return g.platform === plat; });
    function refresh() { act.run(A.api(path + '?refresh=true').then(load.reload)); }
    return h('div', { className: 'app-form' },
      h('div', { className: 'mb-row' }, h('span', { className: 'mb-t3' }, (pool ? 'Listed in ' + pool.name + ' ' : 'Found on the host ') + A.ago(load.data[path].taken_at)),
        h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'refresh', onClick: refresh, disabled: act.state.busy }, 'Look again')),
      h(A.ActionResult, { action: act }),
      inv.problems.map(function (x, i) { return h(MB.Alert, { key: i, tone: 'warning', title: 'Not listed' }, x); }),
      p.files ? (inv.mounts.length ? h('div', null, h('div', { className: 'mb-eyebrow' }, 'File systems (click to add)'),
        h('div', { className: 'mb-row', style: { flexWrap: 'wrap' } }, inv.mounts.map(function (m) {
          return h(MB.Button, { key: m.path, size: 'sm', variant: 'ghost', icon: 'folder', onClick: function () { var l = A.lines(v.paths); if (l.indexOf(m.path) < 0) form.put('paths', l.concat([m.path]).join('\n')); } },
            m.path + ' · ' + A.bytes(m.used_bytes) + ' of ' + A.bytes(m.total_bytes) + ' · ' + m.fs_type);
        }))) : null)
      : !platforms.length ? h(MB.Alert, { tone: 'info', title: pool ? 'No VMs on ' + pool.name : 'No virtual machines or containers here' }, pool ? (pool.kind === 'xcpng' ? 'Templates, snapshots and the control domain are not listed.' : pool.kind === 'vmware' ? 'Templates are not listed.' : 'Hyper-V lists no VMs on this host.') : 'The agent looks for Proxmox VE, KVM/libvirt, Incus, LXD, VirtualBox and Hyper-V. XCP-ng pools, VMware hosts and agentless Hyper-V hosts are added under Hypervisor connections.')
      : h(F, null,
        platforms.length > 1 ? h(A.Field, { label: 'Platform', bind: form.bind('platform'), options: platforms.map(function (x) { return [x, LABEL[x] || x]; }) }) : null,
        h(A.Check, { label: pool ? 'All VMs on ' + pool.name + ', also ones added later' : 'All ' + (LABEL[plat] || plat) + ' guests on this host, also ones added later', hint: 'Untick a guest below to leave it out.', bind: form.check('all') }),
        h('div', { className: 'app-form' }, list.map(function (g) {
          var on = v.all ? !v['x_' + g.id] : !!v['g_' + g.id];
          return h('label', { key: g.id, className: 'app-check' },
            h('input', { type: 'checkbox', checked: on, disabled: !g.modes.length,
              onChange: function (e) { if (v.all) form.put('x_' + g.id, !e.target.checked); else form.put('g_' + g.id, e.target.checked); } }),
            h('span', null, h('b', null, g.name), (g.name !== g.id ? ' · ' + g.id : '') + ' · ' + (g.kind === 'vm' ? 'VM' : 'container') + ' · ' + g.state + (g.disk_bytes ? ' · ' + A.bytes(g.disk_bytes) : ''),
              g.note || !g.modes.length ? h('small', null, g.note || 'cannot be backed up') : null));
        })),
        h(A.Field, { label: 'How', bind: form.bind('mode'), hint: 'A guest that cannot do this uses the best method it has (the job log says so).',
          options: ['snapshot', 'suspend', 'stop'].filter(function (m) { return m !== 'suspend' || plat === 'proxmox' || plat === 'virtualbox' || plat === 'hyperv'; }).map(function (m) { return [m, MODES[m]]; }) })));
  }
  function guestSelection(v, platform, hypervisorId) {
    function picked(prefix) { return Object.keys(v).filter(function (k) { return k.indexOf(prefix) === 0 && v[k]; }).map(function (k) { return k.slice(2); }); }
    var sel = { kind: 'guests', platform: platform, all: !!v.all, mode: v.mode || 'snapshot',
      include: v.all ? [] : picked('g_'), exclude: v.all ? picked('x_') : [] };
    if (hypervisorId) sel.hypervisor_id = hypervisorId;
    return sel;
  }

  /* ------------------------------------------------------------ databases */
  /* Database servers (ADR-008): the engine's own tools dump each database
     straight into restic, on an agent or on the hub. */
  var ENGINES = { postgresql: 'PostgreSQL', mysql: 'MySQL / MariaDB', sqlserver: 'Microsoft SQL Server', oracle: 'Oracle Database', mongodb: 'MongoDB', redis: 'Redis / Valkey', sqlite: 'SQLite', influxdb: 'InfluxDB', elasticsearch: 'Elasticsearch / OpenSearch', clickhouse: 'ClickHouse', cassandra: 'Cassandra / ScyllaDB', etcd: 'etcd', couchdb: 'CouchDB', neo4j: 'Neo4j', firebird: 'Firebird' };
  var READY = ['postgresql', 'mysql', 'sqlserver', 'mongodb', 'redis', 'sqlite', 'etcd', 'firebird', 'couchdb', 'influxdb', 'clickhouse', 'elasticsearch', 'neo4j', 'cassandra', 'oracle'];
  var TOOLS = { postgresql: 'pg_dump, psql', mysql: 'mariadb-dump or mysqldump', sqlserver: 'sqlcmd from mssql-tools18', mongodb: 'mongodump, mongorestore, mongosh', etcd: 'etcdctl (etcd-client)', firebird: 'gbak and isql-fb (firebird-utils)', couchdb: 'curl', influxdb: 'influx (influxdb2-cli)', clickhouse: 'clickhouse-client', elasticsearch: 'curl', neo4j: 'neo4j-admin and cypher-shell', cassandra: 'nodetool and cqlsh', oracle: 'expdp, impdp and sqlplus', redis: 'redis-cli or valkey-cli', sqlite: 'sqlite3' };
  var ADDRESS = { postgresql: 'db.lan:5432', mysql: 'db.lan:3306', sqlserver: 'localhost:1433', mongodb: 'db.lan:27017', etcd: '127.0.0.1:2379', firebird: 'db.lan or db.lan:3050', couchdb: 'couch.lan:5984', influxdb: 'tsdb.lan:8086', clickhouse: 'localhost or localhost:9000', elasticsearch: 'localhost or es.lan:9200', neo4j: 'localhost or localhost:7687', cassandra: 'localhost or localhost:9042', oracle: 'localhost or db.lan:1521', redis: 'cache.lan:6379 or /run/redis/redis-server.sock' };
  /* The server writes these engines' backups on its own disk, so their
     tools run there (the agent on the database server). Every other
     engine's client is installed on the hub (packaging/hub-tools.txt). */
  var ON_SERVER = ['sqlserver', 'oracle', 'clickhouse', 'elasticsearch', 'neo4j', 'cassandra'];
  function dbRunsOn(c, agents) { return c.agent_id ? 'agent ' + ((agents[c.agent_id] || {}).name || '?') : 'this hub'; }
  function DatabaseDialog(p) {
    var x = p.conn, ct = x && x.container, agents = p.agents.filter(function (a) { return !a.revoked_at; });
    var f = A.useForm({ name: x ? x.name : '', engine: x ? x.engine : 'postgresql', on: x ? (x.agent_id || 'hub') : 'hub',
      address: x ? x.address : '', username: x ? x.username : '', password: '', clear_password: false, os_user: x ? x.os_user : '',
      runtime: ct ? ct.runtime : '', cname: ct ? (ct.name || ct.pod || '') : '', namespace: ct && ct.namespace ? ct.namespace : 'default',
      sslmode: x && x.options.sslmode ? x.options.sslmode : '', tls: !!(x && x.options.tls === 'true'),
      mstls: x && x.options.tls === 'verify' ? 'verify' : 'trust', folder: x && (x.options.folder || x.options.service || x.options.java_home) ? (x.options.folder || x.options.service || x.options.java_home) : '',
      authdb: x && x.options.auth_database ? x.options.auth_database : '',
      cacert: x && x.options.cacert || '', cert: x && x.options.cert || '', key: x && x.options.key || '',
      fbdbs: x && x.options.databases || '', estls: x && x.options.tls || 'true' });
    var v = f.v, onServer = ON_SERVER.indexOf(v.engine) >= 0, pg = v.engine === 'postgresql', redis = v.engine === 'redis', sqlite = v.engine === 'sqlite', ms = v.engine === 'sqlserver', mongo = v.engine === 'mongodb', etcd = v.engine === 'etcd', fb = v.engine === 'firebird', couch = v.engine === 'couchdb', influx = v.engine === 'influxdb', ch = v.engine === 'clickhouse', es = v.engine === 'elasticsearch', neo = v.engine === 'neo4j', cass = v.engine === 'cassandra', ora = v.engine === 'oracle';
    function dbBody() {
      var container = !v.runtime || sqlite || ms || mongo || etcd || couch || influx || ch || es || neo || cass ? null : v.runtime === 'kubectl' ? { runtime: 'kubectl', namespace: v.namespace.trim(), pod: v.cname.trim() } : { runtime: v.runtime, name: v.cname.trim() };
      var body = { name: v.name.trim(), engine: v.engine, address: v.address.trim(), username: v.username.trim(), password: v.password, clear_password: !!v.clear_password,
        os_user: v.os_user.trim(), container: container, options: (ora ? Object.assign({ service: v.authdb.trim() }, v.cacert.trim() ? { directory: v.cacert.trim() } : {}, v.key.trim() ? { folder: v.key.trim() } : {}, v.cert.trim() ? { oracle_home: v.cert.trim() } : {}) : null) || (cass ? (v.folder.trim() ? { java_home: v.folder.trim() } : {}) : null) || (neo ? (v.folder.trim() ? { service: v.folder.trim() } : {}) : null) || (es ? Object.assign(v.folder.trim() ? { folder: v.folder.trim() } : {}, v.cacert.trim() ? { cacert: v.cacert.trim() } : {}, v.estls && v.estls !== 'true' ? { tls: v.estls } : {}) : null) || (ch ? Object.assign(v.folder.trim() ? { folder: v.folder.trim() } : {}, v.tls ? { tls: 'true' } : {}) : null) || msOptions(v) || mongoOptions(v) || etcdOptions(v) || (influx ? Object.assign(v.authdb.trim() ? { org: v.authdb.trim() } : {}, v.tls ? { tls: 'true' } : {}) : null) || (fb || couch ? Object.assign(v.fbdbs.trim() ? { databases: v.fbdbs.trim() } : {}, couch && v.tls ? { tls: 'true' } : {}) : null) || (pg && v.sslmode ? { sslmode: v.sslmode } : redis && v.tls ? { tls: 'true' } : {}), agent_id: v.on === 'hub' ? null : v.on };
      return body;
    }
    var pgTls = h(A.Field, { label: 'TLS (sslmode)', bind: f.bind('sslmode'), options: [['', 'Default (prefer)'], ['disable', 'disable'], ['require', 'require'], ['verify-ca', 'verify-ca'], ['verify-full', 'verify-full']] });
    return h(A.FormDialog, { inline: p.inline, title: x ? 'Edit ' + x.name : 'Add a database server', icon: 'server', width: 760, onClose: p.onClose, submitLabel: x ? 'Save' : 'Add server',
      description: sqlite ? 'MagpieBox finds the SQLite files in a folder (or takes one file) and saves each as an SQL dump with sqlite3, read in one transaction while the application keeps writing.'
        : ms ? 'The server writes each database’s backup (BACKUP DATABASE … WITH CHECKSUM) into a folder on its own machine; MagpieBox saves the file and deletes it. So the tools run there: choose the agent on the SQL Server’s machine. The login is tried before anything is saved.'
        : redis ? 'MagpieBox asks the server for a snapshot (as a replica would, with ' + TOOLS.redis + ') and saves it as one RDB file. The login is tried before anything is saved.'
        : 'MagpieBox logs in with the engine’s own tools (' + TOOLS[v.engine] + (onServer ? ', on the server’s machine' : ', installed on every hub') + ') and saves each database as its own snapshot. The login is tried before anything is saved.',
      onSubmit: function () { var body = dbBody(); return x ? put('/databases/' + x.id, body) : post('/databases', body); },
      onTest: function () { return post('/databases/test' + (x ? '?id=' + encodeURIComponent(x.id) : ''), dbBody()); },
      testKey: JSON.stringify(Object.assign({}, dbBody(), { name: '' })), onDone: p.onDone },
      h(A.Field, { label: 'Name', placeholder: 'e.g. app-db', bind: f.bind('name') }),
      h('div', { className: 'mb-field' }, h('label', { htmlFor: 'db-engine' }, 'Engine'),
        h('select', { id: 'db-engine', className: 'mb-input', value: v.engine, disabled: !!x, onChange: function (e) {
            f.put('engine', e.target.value);
            // Server-side engines run on an agent; the others on the hub, which has their tools.
            if (ON_SERVER.indexOf(e.target.value) >= 0 && v.on === 'hub' && agents.length) f.put('on', agents[0].id);
          } },
          Object.keys(ENGINES).map(function (k) { return h('option', { key: k, value: k, disabled: READY.indexOf(k) < 0 }, ENGINES[k] + (READY.indexOf(k) < 0 ? ' (coming)' : '')); }))),
      h(A.Field, { label: 'Tools run on', bind: f.bind('on'), options: [['hub', onServer ? 'This hub (only for a database running on the hub itself)' : 'This hub (its tools are installed)']].concat(agents.map(function (a) { return [a.id, a.name + ' — agent' + (a.online ? '' : ' (offline)')]; })),
        hint: onServer ? 'The agent on the database server: this engine’s server writes the backup on its own disk, and the agent uses the tools installed with the database.'
          : 'This hub reaches the server over the network with its own ' + (TOOLS[v.engine] || 'tools') + '. Or choose an agent, for example on the server’s machine.',
        help: onServer ? 'MagpieBox saves the file the server writes (' + (TOOLS[v.engine] || 'the engine’s own tools') + ' run there). No agent there yet? Add one under Sources › Add source › Another machine.'
          : 'Every hub has these tools: MagpieBox installs them with the hub and keeps them up to date with every upgrade (Settings › About this hub › Tools). On an agent, the machine’s own copies are used. On the server’s own machine a local login (socket, peer or root) often needs no password.' }),
      onServer && v.on === 'hub' ? h(MB.Alert, { tone: 'warning', title: 'Choose the agent on the database server' },
        ENGINES[v.engine] + ' writes its backup files on its own disk, which this hub cannot read. Unless the database runs on the hub itself, pick the agent on its machine above' + (agents.length ? '.' : ': there is none yet. ') ,
        agents.length ? null : h('a', { href: '#sources' }, 'Add one (Sources › Add source › Another machine)')) : null,
      sqlite ? h(F, null,
        h(A.Field, { label: 'Database file or folder (absolute path)', placeholder: '/var/lib/myapp', bind: f.bind('address'), hint: 'A folder is searched four levels deep for SQLite files; each becomes a database you can pick.' }),
        h(A.Field, { label: 'Run sqlite3 as OS user (optional)', bind: f.bind('os_user'), hint: 'The files’ owner, when the tools should not run as root.' }))
      : h(F, null,
      h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Address (empty: the local server)', placeholder: ADDRESS[v.engine], bind: f.bind('address'),
          help: 'Host and port as seen from the machine the tools run on (not from your browser)' + (pg || v.engine === 'mysql' || mongo || redis ? ', or the server’s socket file' : '') + '. Empty means the server on that machine at its usual port. On the server, the port is in its configuration file or in the output of ss -ltnp.' }),
        ms ? h(A.Field, { label: 'SQL login', placeholder: 'magpiebox', bind: f.bind('username'), help: 'Best: a login made only for backups, e.g. CREATE LOGIN magpiebox WITH PASSWORD = \'…\', then a user with that role in each database. Windows logins are not supported by sqlcmd here.', hint: 'Backups need db_backupoperator in each database; restores need dbcreator (or use a sysadmin login).' })
          : h(A.Field, { label: 'Database user (empty: ' + (pg ? 'the OS user’s name' : redis ? 'default' : 'the OS user') + ')', placeholder: pg ? 'backup' : redis ? 'backup' : 'root', bind: f.bind('username'), hint: redis ? 'An ACL user needs +sync +replconf +info.' : undefined,
            help: 'Best: an account made only for backups, with read rights (and restore rights if you restore through MagpieBox). Use Test after saving: it lists what this account can see, so a missing right shows up before the first backup.' })),
      h('div', { className: 'app-grid2' },
        h(A.Field, { label: x && x.has_password ? 'Password (empty: keep)' : 'Password (empty: none)', type: 'password', autoComplete: 'new-password', bind: f.bind('password'), hint: 'Kept in the vault; given to the tools in their environment for each job, never on a command line.',
          help: 'The password of the account above (for InfluxDB the token, for Elasticsearch the user’s password). MagpieBox never shows it again; to change it, type the new one here.' }),
        ms || mongo || etcd || couch || influx || ch || es || cass ? h('span') : neo ? h(A.Field, { label: 'Server’s OS user (empty: neo4j)', bind: f.bind('os_user'), hint: 'neo4j-admin runs as this user, so the database files keep their owner.' }) : h(A.Field, { label: 'Run the tools as OS user (optional)', placeholder: v.on === 'hub' ? '' : pg ? 'postgres' : '', bind: f.bind('os_user'),
          hint: v.on === 'hub' && v.address.trim() ? 'Leave it empty here: over the network the database user and password above log in (this hub has no postgres or mysql account).'
            : pg ? 'For peer login on the server’s machine, e.g. postgres; then no password is needed.' : redis ? 'Usually not needed.' : 'Root on the server’s machine logs in through the socket without a password.' })),
      x && x.has_password ? h(A.Check, { label: 'Remove the stored password', hint: 'For a login that needs none.', bind: f.check('clear_password') }) : null,
      influx ? h(A.Field, { label: 'Organization (empty: the only one)', bind: f.bind('authdb'), help: 'Put the operator token in the password field: backups read InfluxDB’s metadata, which only the operator token may (the one made at setup, or influx auth create --operator).' }) : null,
      ora ? h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Service', placeholder: 'FREEPDB1 or ORCLPDB1', bind: f.bind('authdb'), hint: 'The pluggable database’s service name.' }),
        h(A.Field, { label: 'Directory object (empty: MAGPIEBOX)', bind: f.bind('cacert'), help: 'A DBA makes it once: CREATE DIRECTORY MAGPIEBOX AS \'/var/lib/magpiebox-oracle\' and grants READ, WRITE on it to the login.' })) : null,
      ora ? h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Its folder on this machine (empty: /var/lib/magpiebox-oracle)', bind: f.bind('key'), help: 'Data Pump writes there on the server: choose the agent on its machine; in a container, mount the folder at the same path.' }),
        h(A.Field, { label: 'ORACLE_HOME (optional)', placeholder: '/opt/oracle/product/23ai/dbhome_1', bind: f.bind('cert'), help: 'Where expdp is, when it is not on the PATH. The login needs DATAPUMP_EXP_FULL_DATABASE, DATAPUMP_IMP_FULL_DATABASE, SELECT_CATALOG_ROLE and a quota.' })) : null,
      cass ? h(A.Field, { label: 'Java for nodetool (optional)', placeholder: '/usr/lib/jvm/temurin-17-jre-amd64', bind: f.bind('folder'), help: 'JAVA_HOME for nodetool when the default Java is one Cassandra does not run on. Snapshots are files of each node: add the connection on an agent on every node.' }) : null,
      neo ? h(A.Field, { label: 'systemd service (empty: neo4j)', bind: f.bind('folder'), help: 'Neo4j Community dumps only a stopped database: when a source allows it, MagpieBox stops this service for the dump and starts it again right after. The tools run on the server’s machine (choose the agent there).' }) : null,
      es ? h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'HTTPS', bind: f.bind('estls'), options: [['true', 'Yes, verify the certificate'], ['trust', 'Yes, trust its own certificate'], ['false', 'No (http)']] }),
        h(A.Field, { label: 'CA certificate (optional)', placeholder: '/etc/elasticsearch/certs/http_ca.crt', bind: f.bind('cacert'), hint: 'On the cluster’s machine the CA its package made is used.' })) : null,
      es ? h(A.Field, { label: 'Snapshot folder (optional)', placeholder: '/var/lib/magpiebox-es', bind: f.bind('folder'), help: 'List it in path.repo in elasticsearch.yml (opensearch.yml) on every node and restart: the cluster writes its snapshots there, on its machine (choose the agent there). The login needs the cluster privilege manage and monitor, read, view_index_metadata on the indices.' }) : null,
      ch ? h(A.Field, { label: 'Folder for backup files (optional)', placeholder: '/var/lib/clickhouse/backups/magpiebox', bind: f.bind('folder'), help: 'The server writes its backups there, so it must be inside its backups.allowed_path and on its machine (choose the agent there). Each backup is deleted once saved. The login needs SHOW, SELECT, BACKUP and FILE; restores also CREATE, INSERT and DROP.' }) : null,
      redis || mongo || couch || influx || ch ? h(A.Check, { label: 'TLS', hint: redis ? 'The server listens with TLS (tls-port).' : couch || influx ? 'Use https.' : ch ? 'The native protocol with TLS (--secure, port 9440).' : 'The server requires TLS (net.tls.mode).', bind: f.check('tls') }) : null,
      couch ? h(A.Field, { label: 'Databases (one per line, optional)', multiline: true, rows: 3, bind: f.bind('fbdbs'), help: 'Only needed when the login is not a server admin (only admins may list databases); it must be a member of each. Restores need an admin.' }) : null,
      mongo ? h(A.Field, { label: 'Authentication database (empty: admin)', bind: f.bind('authdb'), hint: 'The backup role is enough for backups; restores need the restore role.' }) : null,
      ms ? h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Server certificate', bind: f.bind('mstls'), options: [['trust', 'Trust it (self-signed, on this machine)'], ['verify', 'Verify it (a CA-signed certificate)']] }),
        h(A.Field, { label: 'Folder for backup files (optional)', placeholder: '/var/tmp/magpiebox-db-stage', bind: f.bind('folder'), hint: 'On the server’s machine, with room for the largest database; each file is deleted once saved.' })) : null),
      fb ? h(A.Field, { label: 'Databases (one per line)', multiline: true, rows: 3, placeholder: '/srv/firebird/shop.fdb\nemployee', bind: f.bind('fbdbs'), help: 'Paths on the server or aliases: a Firebird server has no list of its databases. On the server’s own machine the aliases in databases.conf are added. The login needs a default role with USE_GBAK_UTILITY, SELECT_ANY_OBJECT_IN_DATABASE and ACCESS_ANY_OBJECT_IN_DATABASE (restores: GRANT CREATE DATABASE).' }) : null,
      etcd ? h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'CA certificate (optional)', placeholder: '/etc/kubernetes/pki/etcd/ca.crt', bind: f.bind('cacert'), hint: 'Paths on the machine the tools run on. With any of them the connection uses TLS.' }),
        h(A.Field, { label: 'Client certificate and key (optional)', placeholder: '/etc/kubernetes/pki/etcd/healthcheck-client.crt', bind: f.bind('cert') })) : null,
      etcd ? h(A.Field, { label: 'Client key (optional)', placeholder: '/etc/kubernetes/pki/etcd/healthcheck-client.key', bind: f.bind('key'), hint: 'With authentication on, the user needs the root role to take a snapshot.' }) : null,
      sqlite || ms || mongo || etcd || couch || influx || ch || es || neo || cass ? null : h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Inside a container (optional)', bind: f.bind('runtime'), options: [['', 'No'], ['docker', 'Docker'], ['podman', 'Podman'], ['kubectl', 'Kubernetes pod']] }),
        v.runtime ? h(A.Field, { label: v.runtime === 'kubectl' ? 'Pod' : 'Container name', bind: f.bind('cname') }) : pg ? pgTls : h('span')),
      !sqlite && v.runtime === 'kubectl' ? h(A.Field, { label: 'Namespace', bind: f.bind('namespace'), hint: 'kubectl cannot pass a password safely: use a login without one inside the pod.' }) : null,
      pg && v.runtime ? pgTls : null);
  }
  function msOptions(v) {
    if (v.engine !== 'sqlserver') return null;
    var o = v.mstls === 'verify' ? { tls: 'verify' } : {};
    if (v.folder.trim()) o.folder = v.folder.trim();
    return o;
  }
  function mongoOptions(v) {
    if (v.engine !== 'mongodb') return null;
    var o = v.tls ? { tls: 'true' } : {};
    if (v.authdb.trim()) o.auth_database = v.authdb.trim();
    return o;
  }
  function etcdOptions(v) {
    if (v.engine !== 'etcd') return null;
    var o = {};
    ['cacert', 'cert', 'key'].forEach(function (k) { if (v[k].trim()) o[k] = v[k].trim(); });
    return o;
  }
  function DatabasesCard(p) {
    var core = p.core, dlg = A.useDialog(), act = A.useAction(), list = core.data['/databases'] || [], admin = A.can('admin'), agents = A.index(core.data['/agents']);
    var sel = R.useState(null), pick = sel[0], setPick = sel[1];
    var users = function (x) { return (core.data['/backup-jobs'] || []).filter(function (s) { return s.producer && s.producer.connection_id === x.id; }); };
    return h(MB.BentoCard, { span: 12, flush: true, icon: 'server', title: 'Database servers', meta: list.length + ' connections',
      actions: admin ? h(MB.Button, { size: 'sm', icon: 'plus-circle', onClick: function () { dlg.show('add'); } }, 'Add database server') : null },
      h(A.ActionResult, { action: act }),
      h(A.Table, { cols: ['Name', 'Engine', 'Address', 'Tools run on', 'Sources', ''], empty: 'None yet. PostgreSQL, MySQL/MariaDB, SQL Server, MongoDB, Redis/Valkey, etcd, Firebird, CouchDB, InfluxDB, ClickHouse, Elasticsearch/OpenSearch, Neo4j, Cassandra, Oracle servers and SQLite files are backed up with their own tools, one snapshot per database; other engines follow.', rows: list.map(function (x) {
        return h('tr', { key: x.id }, h('td', null, h('b', null, x.name)),
          h('td', null, ENGINES[x.engine] || x.engine),
          h('td', { className: 'mb-mono' }, x.address || 'local', h('div', { className: 'mb-t3' }, [x.username, x.os_user ? 'as ' + x.os_user : '', x.container ? 'in ' + (x.container.name || x.container.pod) : ''].filter(Boolean).join(' · '))),
          h('td', null, dbRunsOn(x, agents)),
          h('td', null, users(x).map(function (s) { return s.name; }).join(', ') || '—'),
          h('td', { className: 'r' }, admin ? h('div', { className: 'mb-row' },
            h(MB.Button, { size: 'sm', variant: 'ghost', onClick: function () { setPick(x); dlg.show('edit'); } }, 'Edit'),
            h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', disabled: users(x).length > 0, title: users(x).length ? 'Sources use it' : undefined, onClick: function () { setPick(x); dlg.show('delete'); } }, 'Remove')) : null));
      }) }),
      dlg.open === 'add' ? h(DatabaseDialog, { agents: core.data['/agents'] || [], onClose: dlg.close, onDone: core.reload }) : null,
      dlg.open === 'edit' && pick ? h(DatabaseDialog, { conn: pick, agents: core.data['/agents'] || [], onClose: dlg.close, onDone: core.reload }) : null,
      dlg.open === 'delete' && pick ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Remove ' + pick.name + '?', description: 'MagpieBox forgets the server and deletes the stored password. Nothing changes on the server; backups already made stay restorable as files.',
        details: { Name: pick.name, Engine: ENGINES[pick.engine] || pick.engine }, confirmText: 'remove ' + pick.name, actionLabel: 'Remove', onCancel: dlg.close,
        onConfirm: function () { dlg.close(); act.run(del('/databases/' + pick.id).then(core.reload), pick.name + ' removed'); } }) : null);
  }
  /* Which databases of a connection a source backs up, and how. */
  function DbPicker(p) {
    var c = p.conn, path = '/databases/' + c.id + '/inventory', load = A.useLoad([path]), act = A.useAction(), form = p.form, v = form.v;
    var inv = load.data && load.data[path] && load.data[path].inventory;
    var methods = inv && inv.methods.length ? inv.methods : ['logical'];
    R.useEffect(function () { if (inv && methods.indexOf(v.dbmethod) < 0) form.put('dbmethod', methods[0]); }, [!!inv, methods.join(), v.dbmethod]);
    if (!inv) return h('div', { className: 'app-form' }, load.state === 'error' ? h(MB.Alert, { tone: 'warning', title: 'Could not list the databases' }, load.error.message) : h('p', { className: 'mb-t3' }, 'Listing the databases on ' + c.name + '…'));
    var pg = c.engine === 'postgresql', my = c.engine === 'mysql', ms = c.engine === 'sqlserver', mongo = c.engine === 'mongodb';
    var how = { logical: c.engine === 'sqlite' ? 'An SQL dump per database file (read in one transaction while the application runs)' : ms ? 'A full backup per database (BACKUP DATABASE; restores into the same or a newer SQL Server)' : mongo ? 'A dump per database (mongodump --archive; restores into a new database on any MongoDB)' : c.engine === 'influxdb' ? 'A backup per bucket (influx backup; restores into a new bucket)' : c.engine === 'clickhouse' ? 'A backup per database (BACKUP DATABASE; restores under a new name or in place)' : c.engine === 'elasticsearch' ? 'A snapshot per index (restores under a new index name)' : c.engine === 'oracle' ? 'A Data Pump export per schema (restores as a new schema)' : 'A dump per database (portable; restores into any server of the same engine)',
      physical: c.engine === 'redis' ? 'The whole server as one RDB file (restores into the same or a newer version)' : c.engine === 'etcd' ? 'The whole keyspace as one snapshot (etcdctl snapshot save)' : mongo ? 'The whole server in one archive with its oplog (mongodump --oplog: one consistent moment; restored to a folder)' : c.engine === 'influxdb' ? 'The whole server with its metadata (influx backup; restored to a folder)' : c.engine === 'elasticsearch' ? 'The whole cluster with its settings in one snapshot (restored to a folder)' : c.engine === 'oracle' ? 'The whole database (Data Pump FULL=Y; restored to a folder)' : 'The whole server’s files (pg_basebackup; same major version to restore)' };
    var list = inv.databases.filter(function (d) { return v.dbsys || !d.system || v['d_' + d.name]; });
    return h('div', { className: 'app-form' },
      h('div', { className: 'mb-row' }, h('span', { className: 'mb-t3' }, inv.server_version + ' · listed ' + A.ago(load.data[path].taken_at)),
        h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'refresh', onClick: function () { act.run(A.api(path + '?refresh=true').then(load.reload)); }, disabled: act.state.busy }, 'Look again')),
      h(A.ActionResult, { action: act }),
      inv.problems.map(function (x, i) { return h(MB.Alert, { key: 'p' + i, tone: 'warning', title: 'Problem' }, x); }),
      inv.notes.map(function (x, i) { return h(MB.Alert, { key: 'n' + i, tone: 'info', title: 'Note' }, x); }),
      h(A.Field, { label: 'How', bind: form.bind('dbmethod'), options: methods.map(function (m) { return [m, how[m]]; }) }),
      v.dbmethod !== 'physical' ? h(F, null,
        h(A.Check, { label: 'All databases, also ones added later', hint: 'Untick a database below to leave it out.', bind: form.check('dball') }),
        pg || my || ms || mongo ? h(A.Check, { label: 'Show the engine’s own databases', hint: pg ? 'postgres and template1.' : ms ? 'master, model and msdb (master holds the logins).' : mongo ? 'admin (users and roles).' : 'mysql and sys (the mysql database holds the users).', bind: form.check('dbsys') }) : null,
        h('div', { className: 'app-form' }, list.map(function (d) {
          var on = v.dball ? !v['dx_' + d.name] && (v.dbsys || !d.system) : !!v['d_' + d.name];
          return h('label', { key: d.name, className: 'app-check' },
            h('input', { type: 'checkbox', checked: on, onChange: function (e) { if (v.dball) form.put('dx_' + d.name, !e.target.checked); else form.put('d_' + d.name, e.target.checked); } }),
            h('span', null, h('b', null, d.name), d.bytes != null ? ' · ' + A.bytes(d.bytes) : '', d.system ? h('small', null, 'the engine’s own') : null));
        })),
        pg ? h('p', { className: 'mb-hint' }, 'Roles and tablespaces are saved with every run, so a restore to another server can recreate them.') : null,
        c.engine === 'neo4j' ? h(A.Check, { label: 'Stop Neo4j for the dump', help: 'Neo4j Community dumps only a stopped database: the server is down while each database is dumped (not while it is uploaded), then started again. Without this the backup fails.', bind: form.check('stop_server') }) : null,
        my ? h(A.Check, { label: 'Lock the tables while dumping', hint: 'Only for MyISAM tables; InnoDB is dumped in one consistent transaction without locks.', bind: form.check('lock_tables') }) : null) : null,
      inv.logs && (pg || my || ms || mongo) && (pg ? v.dbmethod === 'physical' : v.dbmethod !== 'physical') ? h(F, null,
        h(A.Check, { label: 'Point in time: also save the change log at every run', hint: (pg ? 'The WAL, through a replication slot MagpieBox makes on the server (it keeps WAL there until fetched). ' : ms ? 'A log backup (BACKUP LOG) of each database, which needs the FULL recovery model; MagpieBox then keeps the log chain, so stop other log backups of these databases. ' : mongo ? 'The oplog since the last run (the oplog must hold more than the time between runs). Restoring to a moment replays it with applyOps, which MongoDB allows only to a login with anyAction on anyResource (e.g. root). ' : 'The binary log. ') + 'Schedule the source often (e.g. every 15 minutes); the full backup runs only as often as set below.', bind: form.check('pitr') }),
        v.pitr ? h(A.Field, { label: 'Full backup every (hours)', type: 'number', bind: form.bind('full_every') }) : null)
      : pg && v.dbmethod !== 'physical' && inv.logs ? h('p', { className: 'mb-hint' }, 'Point in time for PostgreSQL builds on whole-server backups: choose that above.') : null);
  }
  function dbSelection(v, connId) {
    function picked(prefix) { return Object.keys(v).filter(function (k) { return k.indexOf(prefix) === 0 && v[k]; }).map(function (k) { return k.slice(prefix.length); }); }
    var phys = v.dbmethod === 'physical';
    return { kind: 'databases', connection_id: connId, all: phys || !!v.dball, include: phys || v.dball ? [] : picked('d_'), exclude: phys || !v.dball ? [] : picked('dx_'),
      system: !!v.dbsys, method: phys ? 'physical' : 'logical', options: Object.assign(v.lock_tables && !phys ? { lock_tables: 'true' } : {}, v.stop_server ? { stop_server: 'true' } : {}),
      point_in_time: !!v.pitr, full_every_hours: v.pitr ? num(v.full_every, 24) : null };
  }
  function dbText(d, core) {
    var c = (core.data['/databases'] || []).filter(function (x) { return x.id === d.connection_id; })[0] || {};
    var what = d.method === 'physical' ? 'the whole server' : d.all ? 'all databases' + (d.exclude.length ? ' except ' + d.exclude.join(', ') : '') : d.include.join(', ');
    return (ENGINES[c.engine] || 'database') + ' ' + (c.name || '?') + ': ' + what + (d.point_in_time ? ' · point in time (full every ' + (d.full_every_hours || 24) + ' h)' : '');
  }
  /* A point-in-time source restored as it was at a moment (UTC). */
  function PointInTime(p) {
    var s = p.source, d = s.producer, c = (p.core.data['/databases'] || []).filter(function (x) { return x.id === d.connection_id; })[0] || {}, pg = c.engine === 'postgresql';
    var now = new Date(Date.now() - 60000).toISOString().slice(0, 19);
    var f = A.useForm({ until: now, folder: '/var/tmp/' + s.name + '-pitr', database: d.include[0] || '', name: '' }), act = A.useAction(), v = f.v;
    var ask = R.useState(false), asking = ask[0], setAsking = ask[1];
    var until = (v.until.length === 16 ? v.until + ':00' : v.until) + 'Z';
    function start() {
      setAsking(false);
      var body = pg ? { until: until, target: { to: 'folder', path: v.folder.trim() } } : { until: until, database: v.database.trim(), target: { to: 'database', name: v.name.trim() } };
      act.run(post('/backup-jobs/' + s.id + '/restore-point-in-time', body).then(function (j) { location.hash = 'job/' + j.id; }));
    }
    var ok = v.until && (pg ? v.folder.trim() : v.database.trim() && v.name.trim());
    return h('div', { className: 'app-form' },
      h(A.Field, { label: 'Moment (UTC)', type: 'datetime-local', bind: f.bind('until'), hint: 'Any moment between the oldest kept full backup and the last saved change log.' }),
      pg ? h(A.Field, { label: 'New data directory on ' + dbRunsOn(c, A.index(p.core.data['/agents'])), bind: f.bind('folder'), hint: 'Must not exist yet. Start PostgreSQL ' + 'on it (its own port): it replays the change log up to the moment and opens. The running server is never touched.' })
        : h(F, null,
          h(A.Field, { label: 'Database', bind: f.bind('database'), placeholder: 'crm' }),
          h(A.Field, { label: 'Restore as new database', bind: f.bind('name'), placeholder: (v.database || 'crm') + '_pitr', hint: c.engine === 'sqlserver' ? 'Must not exist. The full backup and the log backups after it are restored into it, stopping at the moment; the original is never touched.' : 'Must not exist. Only changes to the original database are replayed, into the new one; the original is never touched.' })),
      h(A.ActionResult, { action: act }),
      h(MB.Button, { variant: 'primary', icon: 'refresh', disabled: !ok || act.state.busy, onClick: function () { setAsking(true); } }, 'Restore to this moment'),
      asking ? h(MB.ConfirmDialog, { icon: 'refresh', title: 'Restore ' + s.name + ' as it was at ' + until + '?', description: pg ? 'A new data directory is written; nothing on the running server changes.' : 'A new database is created and filled; the original is left as it is.',
        details: { Moment: until, Into: pg ? v.folder.trim() : v.name.trim() }, confirmText: pg ? 'restore' : v.name.trim(), actionLabel: 'Restore', onCancel: function () { setAsking(false); }, onConfirm: start }) : null);
  }

  /* ------------------------------------------------------------ agents */
  /* How to install, per system: [label, what to do, the command]. */
  function installWays(i) {
    return {
      linux: ['Linux', 'Run this as root on the machine. It downloads the agent from this hub, checks the hub\u2019s key, enrols with a one-time token and starts the agent service (systemd). It needs curl: on a minimal system install it first (Debian and Ubuntu: apt install curl).', i.linux],
      windows: ['Windows (PowerShell)', 'Run this in PowerShell as Administrator (Windows 10 1803+, Server 2019+). It downloads the agent from this hub, checks the hub\u2019s key, enrols and installs the MagpieBox agent service.', i.windows],
      msi: ['Windows (MSI, for RMM or group policy)', 'Download the MSI (' + i.windows_msi_url + ') and install it with this line; it enrols and starts the service. Each token enrols one machine.', i.windows_msi]
    };
  }
  function AddAgentDialog(p) {
    var f = A.useForm({ name: '', hours: 24 }), r = R.useState(null), made = r[0], setMade = r[1];
    var sys = R.useState('linux'), os = sys[0], setOs = sys[1];
    if (made) {
      var ways = installWays(made.install), w = ways[os];
      return h(A.Dialog, { title: 'Install the agent on ' + made.name, icon: 'server', onClose: p.onClose, width: 680,
        footer: h(MB.Button, { variant: 'primary', onClick: p.onClose }, 'Done') },
        h(A.Field, { label: 'Machine', bind: { value: os, onChange: function (e) { setOs(e.target.value); } }, options: Object.keys(ways).map(function (k) { return [k, ways[k][0]]; }) }),
        h('p', { className: 'mb-t2' }, w[1] + ' The token works once, until ' + A.dateTime(made.expires_at) + '.'),
        h('div', { className: 'app-secret mb-mono' }, w[2]),
        h(CopyButton, { text: w[2] }),
        h('p', { className: 'mb-hint' }, 'The machine must reach ' + made.install.url + '. Agent CA fingerprint (SHA-256): ' + made.install.ca_fingerprint));
    }
    return h(A.FormDialog, { title: 'Add an agent', icon: 'server', onClose: p.onClose, submitLabel: 'Create install command', stayOpen: true,
      description: 'An agent backs up the machine it runs on (files, databases, VMs and containers) through this hub. It only connects out to the hub.',
      onSubmit: function () { return post('/agents/tokens', { name: f.v.name.trim(), hours: num(f.v.hours, 24) }); },
      onDone: function (x) { setMade(x); if (p.onDone) p.onDone(); } },
      h(A.Field, { label: 'Name', placeholder: 'e.g. pve-01', hint: 'Letters, digits, - _ .', bind: f.bind('name') }),
      h(A.Field, { label: 'Install command valid for (hours)', type: 'number', bind: f.bind('hours') }));
  }
  function CopyButton(p) {
    var s = R.useState(false), done = s[0], set = s[1];
    return h('div', { className: 'mb-row', style: { marginTop: 8 } }, h(MB.Button, { size: 'sm', icon: done ? 'check' : 'link', onClick: function () {
      try { navigator.clipboard.writeText(p.text).then(function () { set(true); }); } catch (e) { /* copy by hand */ }
    } }, done ? 'Copied' : 'Copy'));
  }
  function agentOnline(a) { return !a.revoked_at && a.online; }
  function agentBadge(a) {
    if (a.revoked_at) return h(MB.Badge, { kind: 'site', state: 'lost', label: 'Revoked' });
    return a.online ? h(MB.Badge, { kind: 'site', state: 'connected', label: 'Online' }) : h(MB.Badge, { kind: 'site', state: 'stale', label: 'Offline' });
  }
  /* The agent's version against the hub's (ADR-013). */
  var UPGRADE_TEXT = { current: 'up to date', available: 'upgrade available', needed: 'upgrade needed: too old for this hub', newer: 'newer than the hub' };
  function agentVersion(a) {
    var u = a.upgrade || {};
    return h(F, null, a.host.agent_version || '—',
      u.status && u.status !== 'current' ? h('div', { className: 'mb-t3' }, UPGRADE_TEXT[u.status] + (u.status === 'newer' ? '' : ' (' + u.hub_version + ')')) : null);
  }
  function AgentsCard(p) {
    var core = p.core, dlg = A.useDialog(), agents = core.data['/agents'] || [], admin = A.can('admin');
    return h(MB.BentoCard, { span: 12, flush: true, icon: 'server', title: 'Agents', meta: agents.filter(function (a) { return !a.revoked_at; }).length + ' machines',
      actions: admin ? h(MB.Button, { size: 'sm', variant: 'primary', icon: 'plus-circle', onClick: function () { dlg.show('add'); } }, 'Add agent') : null },
      h(A.Table, { cols: ['Agent', 'Machine', 'Platforms', 'Version', 'Last contact', 'Status'], empty: 'No agents yet. Add one to back up other servers, VMs and containers.', rows: agents.map(function (a) {
        return h('tr', { key: a.id }, h('td', null, h('a', { href: '#agent/' + a.id }, h('b', null, a.name))),
          h('td', null, a.host.hostname || '—', h('div', { className: 'mb-t3' }, (a.host.os_release || a.host.os || '') + ' · ' + (a.host.arch || '') + ' · ' + (a.last_ip || ''))),
          h('td', { className: 'mb-mono' }, (a.host.platforms || []).join(', ') || '—'),
          h('td', { className: 'mb-mono' }, agentVersion(a)),
          h('td', { className: 'mb-mono' }, a.last_seen_at ? A.ago(a.last_seen_at) : 'never'),
          h('td', null, agentBadge(a)));
      }) }),
      dlg.open === 'add' ? h(AddAgentDialog, { onClose: dlg.close, onDone: core.reload }) : null);
  }
  /* A connection to a hypervisor reached over the network (nothing is
     installed on it): an XCP-ng pool (XAPI with a password), a Hyper-V
     host (SSH with a key made for it, set up by a script the user runs),
     or VMware: an ESXi host's shell over SSH (as for Hyper-V) or the
     vSphere API of ESXi or vCenter (as for XCP-ng). Certificates and host
     keys are pinned: the user compares what the agent read. */
  function HypervisorDialog(p) {
    var x = p.hypervisor, kind = x ? x.kind : p.kind, vmw = kind === 'vmware';
    var agents = p.agents.filter(function (a) { return !a.revoked_at; });
    var f = A.useForm({ name: x ? x.name : '', agent_id: x ? x.agent_id : (agents[0] || {}).id || '',
      via: x ? (/^ssh:\/\//.test(x.url) ? 'ssh' : 'api') : vmw ? 'ssh' : kind === 'hyperv' ? 'ssh' : 'api',
      url: x ? x.url.replace(/^ssh:\/\//, '') : kind === 'xcpng' ? 'https://' : '',
      username: x ? x.username : kind === 'hyperv' ? 'magpiebox' : 'root', password: '', fingerprint: x ? x.fingerprint : '', sha256: '', checked: !!x, key_id: '', script: '', ran: !!x });
    var act = A.useAction(), keyAct = A.useAction(), v = f.v;
    var key = v.via === 'ssh';
    function changeVia(e) {
      var to = e.target.value;
      f.put('via', to); f.put('fingerprint', ''); f.put('sha256', ''); f.put('checked', false); f.put('key_id', ''); f.put('script', ''); f.put('ran', false);
      f.put('url', to === 'api' ? 'https://' : '');
    }
    /* What the hub stores: Hyper-V takes a bare host, VMware says which way in. */
    function address() { var u = v.url.trim(); return vmw && key ? 'ssh://' + u.replace(/^ssh:\/\//, '') : u; }
    function read() {
      f.put('checked', false);
      act.run(post('/hypervisors/fingerprint', { agent_id: v.agent_id, kind: kind, url: address() }).then(function (r) {
        f.put('fingerprint', key ? r.host_key : r.sha256); f.put('sha256', r.sha256);
      }));
    }
    function makeKey() {
      f.put('ran', false);
      keyAct.run(post('/hypervisors/keys', { kind: kind, username: v.username.trim() }).then(function (r) { f.put('key_id', r.key_id); f.put('script', r.setup_script); }));
    }
    function showScript() {
      keyAct.run(A.api('/hypervisors/' + x.id + '/setup-script').then(function (r) { f.put('script', r.setup_script); }));
    }
    var fp = key ? (v.sha256 || (x && v.fingerprint === x.fingerprint ? 'as saved' : '')) : (v.fingerprint || '').replace(/(..)(?!$)/g, '$1:').toUpperCase();
    var ready = v.fingerprint && v.checked && (!key || ((v.key_id || x) && v.ran));
    var what = kind === 'hyperv' ? 'Hyper-V host' : vmw ? 'VMware host' : 'XCP-ng pool';
    var desc = kind === 'hyperv' ? 'MagpieBox backs up the host’s VMs over SSH with a key it makes for this host, as a local account that may only manage Hyper-V. Nothing is installed on the host; an agent that can reach it does the work. (To run the agent on the host itself instead, add an agent and pick “Windows”.)'
      : vmw ? 'MagpieBox backs up the VMs without installing anything; an agent that can reach the host does the work. Each backup reads whole disks (VMware’s disk library cannot be shipped), and restic stores only what changed.'
      : 'MagpieBox backs up the pool’s VMs through its API (XAPI). Nothing is installed on the hosts; an agent that can reach the pool master does the work.';
    function hvBody() {
      var body = key ? { name: v.name.trim(), kind: kind, agent_id: v.agent_id, url: address(), username: v.username.trim(), key_id: v.key_id, fingerprint: v.fingerprint }
        : { name: v.name.trim(), kind: kind, agent_id: v.agent_id, url: address(), username: v.username.trim(), password: v.password, fingerprint: v.fingerprint };
      return body;
    }
    return h(A.FormDialog, { inline: p.inline, title: x ? 'Edit ' + x.name : 'Add ' + (vmw ? 'a VMware host or vCenter' : kind === 'hyperv' ? 'a Hyper-V host' : 'an XCP-ng pool'), icon: 'server', width: 760, onClose: p.onClose, submitLabel: x ? 'Save' : kind === 'xcpng' ? 'Add pool' : 'Add host',
      description: desc, disabled: !ready, testDisabled: !ready,
      onSubmit: function () { var body = hvBody(); return x ? put('/hypervisors/' + x.id, body) : post('/hypervisors', body); },
      onTest: function () { return post('/hypervisors/test' + (x ? '?id=' + encodeURIComponent(x.id) : ''), hvBody()); },
      testKey: JSON.stringify(Object.assign({}, hvBody(), { name: '' })), onDone: p.onDone },
      h(A.Field, { label: 'Name', placeholder: kind === 'hyperv' ? 'e.g. hv-01' : vmw ? 'e.g. esx-01 or vcenter' : 'e.g. xcp-pool', bind: f.bind('name') }),
      vmw ? h('div', { className: 'mb-field' }, h('label', { htmlFor: 'hv-via' }, 'How MagpieBox reaches it'),
        h('select', { id: 'hv-via', className: 'mb-input', value: v.via, disabled: !!x, onChange: changeVia },
          h('option', { value: 'ssh' }, 'SSH to an ESXi host (works with the free licence)'),
          h('option', { value: 'api' }, 'vSphere API of an ESXi host or vCenter (user and password)')),
        h('span', { className: 'mb-hint' }, key ? 'Uses the host’s own commands. The account needs the Administrator role: ESXi allows no less for its shell.'
          : 'Taking snapshots through the API needs a licence that allows it (a paid ESXi or vCenter licence, or the 60-day evaluation); the free ESXi licence refuses. ' + (x ? 'To switch, remove the connection and add it again.' : ''))) : null,
      h(A.Field, { label: 'Through agent', bind: f.bind('agent_id'), options: agents.map(function (a) { return [a.id, a.name + (a.online ? '' : ' (offline)')]; }), help: 'Pick an agent on a machine near the host with room for its work: VM disks stream through it to restic. It needs network access to the host; the Read button below checks that.', hint: key ? 'Any agent that can reach the host on its SSH port (22). Backups and restores stream through it.' : 'Any agent that can reach ' + (vmw ? 'the host or vCenter' : 'the pool master') + ' on port 443. Backups and restores stream through it.' }),
      key ? h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Host name or IP', help: 'The name or address the agent uses to reach the host. On ESXi it is on the host’s console screen; on Windows, run ipconfig (or hostname) on the host.', placeholder: (vmw ? 'esx-01.lan' : 'hv-01.lan') + ' or 192.168.1.30 (optionally :port)', bind: f.bind('url') }),
        h(A.Field, { label: vmw ? 'Account on the host' : 'Local account on the host', bind: f.bind('username'), hint: vmw ? 'root, or an account with the Administrator role.' : 'The setup script creates it (Hyper-V Administrators only, SSH key only).' }))
      : h(F, null,
        h(A.Field, { label: vmw ? 'ESXi host or vCenter address' : 'Pool master address', help: vmw ? 'The https address you open in a browser to manage the host or vCenter.' : 'The https address of the pool master (XenCenter or Xen Orchestra shows which host is master).', placeholder: vmw ? 'https://vcenter.lan' : 'https://192.168.1.20', bind: f.bind('url') }),
        h('div', { className: 'app-grid2' },
          h(A.Field, { label: 'User', bind: f.bind('username'), help: vmw ? 'Least: a role with Datastore › Browse and Low level file operations; Virtual machine › Snapshot management, Interaction › Power on/off, Inventory › Register; Resource › Assign virtual machine to resource pool.' : undefined }),
          h(A.Field, { label: x ? 'Password (empty: keep)' : 'Password', type: 'password', autoComplete: 'new-password', bind: f.bind('password'), hint: 'Kept in the vault; sent to the agent for each job only.' }))),
      key ? h(F, null,
        h('div', { className: 'mb-eyebrow' }, '1 · Prepare the host'),
        h('div', { className: 'mb-row' },
          x ? h(MB.Button, { size: 'sm', icon: 'file', onClick: showScript, disabled: keyAct.state.busy }, 'Show its setup script') : null,
          h(MB.Button, { size: 'sm', icon: 'shield', variant: x ? 'ghost' : undefined, onClick: makeKey, disabled: keyAct.state.busy || !v.username.trim() }, x ? 'Make a new key…' : 'Make a key and setup script')),
        h(A.ActionResult, { action: keyAct }),
        v.script ? h(F, null,
          h('p', { className: 'mb-t2' }, vmw ? 'Turn on SSH on the ESXi host, then paste these lines into its shell as root. They authorize this key for the account, for running commands only. Safe to run again.'
            : 'Run this in PowerShell as Administrator on the Hyper-V host. It turns on OpenSSH Server, creates the account, lets it manage Hyper-V and read the VM folders, and authorizes this key only. It is safe to run again (do so after adding VMs in new folders).'),
          h('pre', { className: 'app-secret mb-mono', style: { maxHeight: 220, overflow: 'auto', whiteSpace: 'pre' } }, v.script),
          h(CopyButton, { text: v.script }),
          v.key_id ? h(A.Check, { label: 'I ran it on the host', hint: x ? 'The new key replaces the old one when you save.' : 'The key is held by the hub for an hour; save the connection before then.', bind: f.check('ran') }) : null) : null,
        h('div', { className: 'mb-eyebrow' }, '2 · Check the host key')) : null,
      h('div', { className: 'mb-row' }, h(MB.Button, { size: 'sm', icon: 'shield', onClick: read, disabled: act.state.busy || !v.agent_id || v.url.trim().length < (key ? 1 : 9) }, act.state.busy ? 'Reading…' : key ? 'Read the host key' : 'Read the certificate')),
      h(A.ActionResult, { action: act }),
      v.fingerprint ? h(F, null,
        h('div', { className: 'app-secret mb-mono' }, (key ? '' : 'SHA-256 ') + fp),
        key ? h('p', { className: 'mb-hint' }, 'The setup script prints the host’s fingerprint at the end; or on the host: ', h('code', null, vmw ? 'ssh-keygen -l -f /etc/ssh/ssh_host_rsa_key.pub' : 'ssh-keygen -l -f C:\\ProgramData\\ssh\\ssh_host_ed25519_key.pub'))
          : vmw ? h('p', { className: 'mb-hint' }, 'On an ESXi host’s shell: ', h('code', null, 'openssl x509 -in /etc/vmware/ssl/rui.crt -noout -fingerprint -sha256'), '; for vCenter, your browser’s certificate details show the SHA-256 fingerprint.')
          : h('p', { className: 'mb-hint' }, 'Compare it on the pool master’s console: ', h('code', null, 'openssl x509 -in /etc/xensource/xapi-ssl.pem -noout -fingerprint -sha256')),
        h(A.Check, { label: key ? 'It matches the host’s fingerprint' : 'It matches the fingerprint on the ' + (vmw ? 'host or vCenter' : 'pool master'), hint: 'A different one later stops backups until you confirm it again.', bind: f.check('checked') })) : null);
  }
  function HypervisorsCard(p) {
    var core = p.core, dlg = A.useDialog(), act = A.useAction(), hvs = core.data['/hypervisors'] || [], admin = A.can('admin'), agents = A.index(core.data['/agents']);
    var sel = R.useState(null), pick = sel[0], setPick = sel[1];
    var noAgents = !(core.data['/agents'] || []).length;
    var users = function (x) { return (core.data['/backup-jobs'] || []).filter(function (s) { return s.producer && s.producer.hypervisor_id === x.id; }); };
    var addBtn = function (kind, label) { return h(MB.Button, { size: 'sm', icon: 'plus-circle', disabled: noAgents, title: noAgents ? 'Add an agent first' : undefined, onClick: function () { dlg.show('add-' + kind); } }, label); };
    return h(MB.BentoCard, { span: 12, flush: true, icon: 'server', title: 'Hypervisor connections', meta: hvs.length + ' hosts and pools',
      actions: admin ? h('div', { className: 'mb-row' }, addBtn('vmware', 'Add VMware host'), addBtn('hyperv', 'Add Hyper-V host'), addBtn('xcpng', 'Add XCP-ng pool')) : null },
      h(A.ActionResult, { action: act }),
      h(A.Table, { cols: ['Name', 'Type', 'Address', 'Through agent', 'Sources', ''], empty: 'None yet. VMware hosts and vCenter, XCP-ng pools and Hyper-V hosts can be backed up without installing anything on them: an agent nearby reaches them over the network.', rows: hvs.map(function (x) {
        return h('tr', { key: x.id }, h('td', null, h('b', null, x.name)),
          h('td', null, hvType(x)),
          h('td', { className: 'mb-mono' }, x.url, h('div', { className: 'mb-t3' }, x.username)),
          h('td', null, (agents[x.agent_id] || {}).name || '?'),
          h('td', null, users(x).map(function (s) { return s.name; }).join(', ') || '—'),
          h('td', { className: 'r' }, admin ? h('div', { className: 'mb-row' },
            h(MB.Button, { size: 'sm', variant: 'ghost', onClick: function () { setPick(x); dlg.show('edit'); } }, 'Edit'),
            h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', disabled: users(x).length > 0, title: users(x).length ? 'Sources use it' : undefined, onClick: function () { setPick(x); dlg.show('delete'); } }, 'Remove')) : null));
      }) }),
      dlg.open === 'add-hyperv' || dlg.open === 'add-xcpng' || dlg.open === 'add-vmware' ? h(HypervisorDialog, { kind: dlg.open.slice(4), agents: core.data['/agents'] || [], onClose: dlg.close, onDone: core.reload }) : null,
      dlg.open === 'edit' && pick ? h(HypervisorDialog, { hypervisor: pick, agents: core.data['/agents'] || [], onClose: dlg.close, onDone: core.reload }) : null,
      dlg.open === 'delete' && pick ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Remove ' + pick.name + '?', description: /^ssh:\/\//.test(pick.url) || pick.kind === 'hyperv'
          ? 'MagpieBox forgets the host and deletes its key. Nothing changes on the host (remove the account and key there yourself); backups already made stay restorable.'
          : 'MagpieBox forgets the address and deletes the stored password. Nothing changes there; backups already made stay restorable as files.',
        details: { Name: pick.name, Address: pick.url }, confirmText: 'remove ' + pick.name, actionLabel: 'Remove', onCancel: dlg.close,
        onConfirm: function () { dlg.close(); act.run(A.api('/hypervisors/' + pick.id, { method: 'DELETE' }).then(core.reload), pick.name + ' removed'); } }) : null);
  }

  window.MBPages.agent = function AgentPage(p) {
    var at = A.subTab(p.route, ['overview', 'link', 'sources']), tab = at.tab;
    var core = p.core, id = at.id, dlg = A.useDialog(), act = A.useAction(), inst = A.useLoad(A.can('admin') ? ['/agents/install'] : []);
    if (!core.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Agent' }, A.cardState(core))));
    var a = (core.data['/agents'] || []).filter(function (x) { return x.id === id; })[0];
    if (!a) return h(MB.BentoGrid, null, h(MB.BentoCard, { span: 12, title: 'Agent', state: 'empty', stateTitle: 'No such agent' }));
    var sources = (core.data['/backup-jobs'] || []).filter(function (s) { return s.agent_id === id; });
    var up = inst.data && inst.data['/agents/install'];
    return h(MB.BentoGrid, null,
      h('div', { className: 'mb-span-12 app-back' }, h('a', { href: '#sources/machines' }, '← Sources')),
      h(A.Tiles, null,
        h(A.Tile, { href: '#agent/' + id, icon: a.revoked_at ? 'ban' : a.online ? 'connected' : 'disconnect', tone: a.revoked_at ? 'danger' : a.online ? 'good' : 'warning', value: a.revoked_at ? 'Revoked' : a.online ? 'Online' : 'Offline', label: a.host.hostname || a.name, sub: a.last_seen_at ? 'last contact ' + A.ago(a.last_seen_at) : '' }),
        h(A.Tile, { href: '#agent/' + id + '/link', icon: 'activity', value: a.link ? A.rate(a.link.up_bytes_per_s) : '—', label: 'Upload to the hub', sub: a.link ? 'measured ' + A.ago(a.link.measured_at) : 'not measured yet' }),
        h(A.Tile, { href: '#agent/' + id + '/sources', icon: 'folder', value: String(sources.length), label: 'Backup jobs from it', sub: (a.host.platforms || []).join(', ') || 'folders' })),
      h(A.Tabs, { base: 'agent/' + id, active: tab, label: 'Agent sections', tabs: [
        { id: 'overview', label: 'Overview', icon: 'server' },
        { id: 'link', label: 'Link to the hub', icon: 'link' },
        { id: 'sources', label: 'Backup jobs', icon: 'folder' }] }),
      h('div', { className: 'mb-span-12' }, h(A.ActionResult, { action: act })),
      tab !== 'overview' ? null : h(MB.BentoCard, { span: 8, icon: 'server', title: a.name, meta: a.host.hostname, actions: agentBadge(a) },
        h(A.Kv, { items: { Machine: a.host.hostname, System: a.host.os_release + ' (' + a.host.os + ', ' + a.host.arch + ')', Platforms: (a.host.platforms || []).join(', ') || 'none found', 'Agent version': a.host.agent_version, restic: a.host.restic_version, 'Last contact': a.last_seen_at ? A.dateTime(a.last_seen_at) + ' from ' + (a.last_ip || '') : 'never', Enrolled: A.dateTime(a.enrolled_at) + ' (token by ' + a.enrolled_by + ')', 'Certificate until': A.date(a.cert_not_after) + (a.cert_renewed_at ? ' (renewed ' + A.date(a.cert_renewed_at) + ')' : '') + ' · renews by itself', Revoked: a.revoked_at ? A.dateTime(a.revoked_at) : null } }),
        A.can('admin') && !a.revoked_at ? h('div', { className: 'app-actions' }, h(MB.Button, { variant: 'ghost', icon: 'ban', onClick: function () { dlg.show('revoke'); } }, 'Revoke…')) : null),
      tab !== 'overview' ? null : h(MB.BentoCard, { span: 4, icon: 'refresh', title: 'Upgrade', meta: a.upgrade ? UPGRADE_TEXT[a.upgrade.status] : '' },
        h('p', { className: 'mb-t2' }, 'This agent: ' + (a.host.agent_version || '—') + ' · this hub: ' + ((a.upgrade || {}).hub_version || '—')),
        a.upgrade && a.upgrade.can_upgrade && A.can('admin') ? h(F, null,
          h('p', { className: 'mb-t3' }, 'The agent fetches the new version from this hub, checks the release signature, and swaps itself. If the new version cannot reach the hub within a few minutes, the previous one comes back by itself.'),
          h('div', { className: 'app-actions' }, h(MB.Button, { variant: 'primary', icon: 'refresh', disabled: act.state.busy || !agentOnline(a), title: agentOnline(a) ? undefined : 'The agent is offline', onClick: function () { dlg.show('upgrade'); } }, act.state.busy ? 'Starting…' : 'Upgrade to ' + a.upgrade.hub_version)))
          : a.upgrade && a.upgrade.why_not ? h('p', { className: 'mb-t3' }, a.upgrade.why_not + '.') : null,
        up ? (function () {
          var win = a.host.os === 'windows', cmd = win ? up.windows_upgrade : up.linux_upgrade;
          return h(F, null, h('p', { className: 'mb-t3' }, 'Or by hand: ' + (win ? 'run in PowerShell as Administrator on ' : 'run as root on ') + (a.host.hostname || 'the machine') + ' to install the agent version this hub serves. It stays enrolled.'), h('div', { className: 'app-secret mb-mono' }, cmd), h(CopyButton, { text: cmd }));
        })() : h('p', { className: 'mb-t3' }, 'Admins see the upgrade command here.')),
      tab !== 'link' ? null : h(MB.BentoCard, { span: 12, icon: 'link', title: 'Link to the hub', meta: a.link ? 'measured ' + A.ago(a.link.measured_at) : 'not measured yet',
        actions: A.can('operator') && !a.revoked_at ? h(MB.Button, { size: 'sm', icon: 'refresh', disabled: act.state.busy || !agentOnline(a), title: agentOnline(a) ? undefined : 'The agent is offline', onClick: function () { act.run(post('/agents/' + a.id + '/probe', {}).then(core.reload), 'Link tested'); } }, act.state.busy ? 'Testing… (about 15 s)' : 'Test link') : null },
        a.link ? h(A.Kv, { items: { Upload: A.rate(a.link.up_bytes_per_s) + ' (backups use this)', Download: A.rate(a.link.down_bytes_per_s) + ' (restores onto the machine)', 'Round trip': a.link.rtt_ms.toFixed(1) + ' ms' } })
          : h('p', { className: 'mb-t3' }, 'A short test (about 5 s each way) shows how fast backups from this machine can be. It only runs when you start it.')),
      tab !== 'sources' ? null : h(MB.BentoCard, { span: 12, flush: true, icon: 'folder', title: 'Backup jobs from this machine', meta: String(sources.length) },
        h(A.Table, { cols: ['Source', 'What', 'Status'], empty: 'No sources yet: add one under Backup jobs & sources and choose this agent.', rows: sources.map(function (s) {
          return h('tr', { key: s.id }, h('td', null, h('a', { href: '#source/' + s.id }, h('b', null, s.name))),
            h('td', { className: 'mb-mono' }, s.producer && s.producer.kind === 'command' ? 'output of ' + s.producer.command.join(' ') : s.paths.join(', ')),
            h('td', null, s.enabled ? 'enabled' : 'disabled'));
        }) })),
      dlg.open === 'upgrade' && a.upgrade ? h(MB.ConfirmDialog, { icon: 'refresh', title: 'Upgrade agent ' + a.name + '?', description: 'The agent restarts with the new version. A backup on this machine cannot start during the minute or so this takes.', details: { Agent: a.name + ' · ' + (a.host.hostname || ''), From: a.host.agent_version, To: a.upgrade.hub_version }, confirmText: 'upgrade ' + a.name, actionLabel: 'Upgrade', onCancel: dlg.close,
        onConfirm: function () { dlg.close(); act.run(post('/agents/' + a.id + '/upgrade', {}).then(core.reload), 'Upgrade started: the Activity page shows when it is done'); } }) : null,
      dlg.open === 'revoke' ? h(MB.ConfirmDialog, { icon: 'ban', title: 'Revoke agent ' + a.name + '?', description: 'Its certificate is refused from now on and its sources are disabled. Backups already made stay restorable.', details: { Agent: a.name + ' · ' + (a.host.hostname || ''), Sources: String(sources.length) }, impact: 'To use the machine again, enrol it with a new install command.', confirmText: 'revoke ' + a.name, actionLabel: 'Revoke agent', onCancel: dlg.close, onConfirm: function () { dlg.close(); act.run(post('/agents/' + a.id + '/revoke').then(core.reload), a.name + ' revoked'); } }) : null);
  };

  /* ------------------------------------------------------------ policies */
  var KEEP = [['keep_last', 'Last'], ['keep_hourly', 'Hourly'], ['keep_daily', 'Daily'], ['keep_weekly', 'Weekly'], ['keep_monthly', 'Monthly'], ['keep_yearly', 'Yearly']];
  function PolicyDialog(p) {
    var x = p.policy, init = { name: x ? x.name : '', guard_keep_newest: x ? x.guard_keep_newest : 3, guard_min_age_days: x ? x.guard_min_age_days : 0 };
    KEEP.forEach(function (k) { init[k[0]] = x ? x[k[0]] : (k[0] === 'keep_daily' ? 7 : k[0] === 'keep_weekly' ? 4 : k[0] === 'keep_monthly' ? 6 : 0); });
    var form = A.useForm(init);
    return h(A.FormDialog, { title: x ? 'Edit policy ' + x.name : 'Add a retention policy', icon: 'scissors', onClose: p.onClose, submitLabel: x ? 'Save' : 'Add policy',
      description: 'How many snapshots to keep. Older ones are forgotten and their space reclaimed (on shelf disks: at the next plug-in).',
      onSubmit: function () {
        var body = { name: form.v.name.trim(), guard_keep_newest: num(form.v.guard_keep_newest, 1), guard_min_age_days: num(form.v.guard_min_age_days, 0) };
        KEEP.forEach(function (k) { body[k[0]] = num(form.v[k[0]], 0); });
        return x ? put('/policies/' + x.id, body) : post('/policies', body);
      }, onDone: p.onDone },
      h(A.Field, { label: 'Name', placeholder: 'e.g. daily-90d', bind: form.bind('name') }),
      h('div', { className: 'mb-eyebrow' }, 'Keep'),
      h('div', { className: 'app-grid2' }, KEEP.map(function (k) { return h(A.Field, { key: k[0], label: k[1], type: 'number', bind: form.bind(k[0]) }); })),
      h('div', { className: 'mb-eyebrow' }, 'Safety guards'),
      h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Never remove the newest', type: 'number', hint: 'snapshots of a source, across all disks', bind: form.bind('guard_keep_newest') }),
        h(A.Field, { label: 'Never remove younger than (days)', type: 'number', bind: form.bind('guard_min_age_days') })));
  }

  /* ------------------------------------------------------------ schedules */
  var DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
  function hhmm(t) { var m = /^(\d{1,2}):(\d{2})$/.exec((t || '').trim()); return m ? [num(m[1], -1), num(m[2], -1)] : null; }
  function builderOf(v) {
    var t = hhmm(v.time);
    if (v.every === 'hours') return { every: 'hours', n: num(v.n, 4), minute: num(v.minute, 0) };
    if (v.every === 'day' && t) return { every: 'day', hour: t[0], minute: t[1] };
    if (v.every === 'week' && t) return { every: 'week', days: DAYS.map(function (_, i) { return i; }).filter(function (i) { return v['d' + i]; }), hour: t[0], minute: t[1] };
    if (v.every === 'month' && t) return { every: 'month', day: num(v.day, 1), hour: t[0], minute: t[1] };
    return null;
  }
  function cronOf(v) {
    if (v.every === 'cron') return (v.cron || '').trim();
    var b = builderOf(v);
    if (!b) return '';
    if (b.every === 'hours') return b.minute + ' ' + (b.n === 1 ? '*' : '*/' + b.n) + ' * * *';
    if (b.every === 'day') return b.minute + ' ' + b.hour + ' * * *';
    if (b.every === 'week') return b.minute + ' ' + b.hour + ' * * ' + (b.days.length ? b.days.join(',') : '?');
    return b.minute + ' ' + b.hour + ' ' + b.day + ' * *';
  }
  function SchedulePreview(p) {
    var s = R.useState(null), r = s[0], set = s[1];
    R.useEffect(function () {
      if (!p.cron || p.cron.indexOf('?') >= 0) { set({ error: 'Choose at least one day.' }); return undefined; }
      var live = true, t = setTimeout(function () {
        api('/schedules/preview?n=3&cron=' + encodeURIComponent(p.cron)).then(function (x) { if (live) set(x); }, function (e) { if (live) set({ error: e.message }); });
      }, 300);
      return function () { live = false; clearTimeout(t); };
    }, [p.cron]);
    if (!r) return null;
    if (r.error) return h('span', { className: 'mb-hint' }, r.error);
    return h('span', { className: 'mb-hint ok' }, 'Next runs (' + r.time_zone + '): ' + r.next.map(function (x) { return A.dateTime(x); }).join(' · ') + ' · cron ', h('code', null, r.cron));
  }
  function ScheduleDialog(p) {
    var x = p.schedule, core = p.core;
    var dests = (core.data['/destinations'] || []).filter(function (d) { return d.state !== 'retired' && d.state !== 'new' && d.state !== 'unknown_foreign'; });
    var picked = {};
    if (x && x.targets && x.targets.destinations) x.targets.destinations.forEach(function (id) { picked['t_' + id] = true; });
    var form = A.useForm(Object.assign({
      name: x ? x.name : '', source_id: x ? x.source_id : ((core.data['/backup-jobs'] || [])[0] || {}).id || '',
      every: x ? 'cron' : 'day', cron: x ? x.cron : '', n: 4, minute: 0, time: '02:00', day: 1, d1: true, d2: true, d3: true, d4: true, d5: true,
      window_hours: x ? x.window_hours : 48, target: x && x.targets && x.targets.destinations ? 'pick' : 'any',
      eject_after: x ? x.eject_after : true, check_data: x ? x.check_data : true, reminders: x ? x.reminders : '4h, 24h, every 24h',
      escalate_after_hours: x && x.escalate_after_hours !== null ? x.escalate_after_hours : '', enabled: x ? x.enabled : true,
      fallback_id: x && x.fallback_id ? x.fallback_id : '', fallback_accepted: !!(x && x.fallback_id)
    }, picked));
    var online = dests.filter(function (d) { return d.class === 'online'; });
    var v = form.v, cron = cronOf(v);
    return h(A.FormDialog, { title: x ? 'Edit schedule ' + x.name : 'Add a schedule', icon: 'calendar', width: 640, onClose: p.onClose, submitLabel: x ? 'Save' : 'Add schedule',
      onSubmit: function () {
        var b = v.every === 'cron' ? null : builderOf(v);
        var ids = dests.filter(function (d) { return v['t_' + d.id]; }).map(function (d) { return d.id; });
        var body = {
          name: v.name.trim(), source_id: v.source_id, cron: b ? null : cron, builder: b, window_hours: num(v.window_hours, 48),
          targets: v.target === 'any' ? { any: 'removable' } : { destinations: ids },
          eject_after: !!v.eject_after, check_data: !!v.check_data, reminders: v.reminders, enabled: !!v.enabled,
          escalate_after_hours: String(v.escalate_after_hours).trim() === '' ? null : num(v.escalate_after_hours, null),
          fallback_id: v.fallback_id || null, fallback_accepted: !!(v.fallback_id && v.fallback_accepted)
        };
        return x ? put('/schedules/' + x.id, body) : post('/schedules', body);
      }, onDone: p.onDone },
      h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Name', placeholder: 'e.g. nightly', bind: form.bind('name') }),
        h(A.Field, { label: 'Source', bind: form.bind('source_id'), options: (core.data['/backup-jobs'] || []).map(function (s) { return [s.id, s.name]; }) })),
      h('div', { className: 'mb-eyebrow' }, 'When (' + 'hub time zone)'),
      h(A.Field, { label: 'How often', bind: form.bind('every'), options: [['hours', 'Every few hours'], ['day', 'Every day'], ['week', 'On days of the week'], ['month', 'Once a month'], ['cron', 'Cron line']] }),
      v.every === 'hours' ? h('div', { className: 'app-grid2' }, h(A.Field, { label: 'Every N hours', type: 'number', bind: form.bind('n') }), h(A.Field, { label: 'At minute', type: 'number', bind: form.bind('minute') })) : null,
      v.every === 'day' || v.every === 'week' || v.every === 'month' ? h('div', { className: 'app-grid2' }, h(A.Field, { label: 'Time (HH:MM)', placeholder: '02:00', bind: form.bind('time') }), v.every === 'month' ? h(A.Field, { label: 'Day of month (1-28)', type: 'number', bind: form.bind('day') }) : h('span')) : null,
      v.every === 'week' ? h('div', { className: 'mb-row' }, DAYS.map(function (d, i) { return h(A.Check, { key: d, label: d, bind: form.check('d' + i) }); })) : null,
      v.every === 'cron' ? h(A.Field, { label: 'Cron line (minute hour day month weekday)', placeholder: '30 2 * * *', bind: form.bind('cron') }) : null,
      h(SchedulePreview, { cron: cron }),
      h('div', { className: 'mb-eyebrow' }, 'Where'),
      h(A.Field, { label: 'Destination', bind: form.bind('target'), options: [['any', 'Any shelf disk (the planner picks and asks for it)'], ['pick', 'These destinations']] }),
      v.target === 'pick' ? h('div', { className: 'app-form' }, dests.map(function (d) { return h(A.Check, { key: d.id, label: A.destName(d), hint: d.class === 'online' ? A.kindLabel(d) : 'USB disk', bind: form.check('t_' + d.id) }); })) : null,
      h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Window (hours)', type: 'number', hint: 'How long the job may wait for its disk before it is missed.', bind: form.bind('window_hours') }),
        h(A.Field, { label: 'Reminders', hint: 'e.g. 4h, 24h, every 24h', bind: form.bind('reminders') })),
      h(A.Field, { label: 'Escalate after (hours, optional)', type: 'number', bind: form.bind('escalate_after_hours') }),
      h(A.Field, { label: 'Fallback storage (optional)', hint: 'When no destination is connected at the due time, the backup goes here and moves to its destination when that is connected.',
        bind: form.bind('fallback_id'), options: [['', 'None: wait for the destination']].concat(online.map(function (d) { return [d.id, A.destName(d) + ' · ' + A.kindLabel(d)]; })) }),
      v.fallback_id ? h(A.Check, { label: 'I agree to how the fallback works',
        hint: 'A fallback backup is a full backup when the fallback holds nothing for this source, and it runs only if it fits. Once it has been copied to its destination and checked, it is removed from the fallback.',
        bind: form.check('fallback_accepted') }) : null,
      h(A.Check, { label: 'Eject the disk when done', bind: form.check('eject_after') }),
      h(A.Check, { label: 'Read back 1/12 of the data each run', hint: 'Turn off for paid cloud storage that charges for downloads.', bind: form.check('check_data') }),
      h(A.Check, { label: 'Enabled', bind: form.check('enabled') }));
  }

  function DryRun() {
    var s = R.useState(null), r = s[0], set = s[1], act = A.useAction(), at = A.useForm({ at: '' });
    function run() {
      var q = at.v.at.trim() ? '?at=' + encodeURIComponent(new Date(at.v.at).toISOString()) : '';
      act.run(api('/plan/dry-run' + q).then(set));
    }
    return h(F, null,
      h('div', { className: 'app-form' }, h(A.Field, { label: 'Plan as of (empty: now)', type: 'datetime-local', bind: at.bind('at') }),
        h('div', { className: 'mb-row' }, h(MB.Button, { icon: 'search', onClick: run, disabled: act.state.busy }, 'Run dry run')), h(A.ActionResult, { action: act })),
      r ? h('div', { className: 'app-form' },
        h('p', { className: 'mb-t2' }, r.jobs.length + ' jobs due by ' + A.dateTime(r.at) + '. Nothing is changed.'),
        r.plan.choices.map(function (c, i) { return h(MB.Alert, { key: i, tone: c.available_now ? 'good' : 'info', title: c.destination_name + ' · ' + c.jobs.length + ' jobs' + (c.available_now ? ' · available now' : ' · needs plugging in') }, c.reason + ' · ~' + A.bytes(c.estimated_bytes)); }),
        r.plan.unplaced.map(function (u, i) { return h(MB.Alert, { key: 'u' + i, tone: 'warning', title: 'Cannot be placed: ' + u.job }, u.reasons.join(' · ')); })) : null);
  }

  /* ------------------------------------------------------------ notifications */
  var SEVERITIES = [['info', 'Info and above'], ['warning', 'Warnings and errors'], ['error', 'Errors only']];
  function ChannelDialog(p) {
    var form = A.useForm({ kind: 'email', name: '', host: '', port: 587, security: 'start_tls', username: '', password: '', from: '', url: '', secret: '',
      server: 'https://ntfy.sh', topic: '', token: '', chat_id: '', phone_number_id: '', to: '', template: '', language: 'en',
      routing_key: '', api_url: '', target: '', version: 'v2c', community: '', user: '', auth: 'SHA-256', privacy: 'AES', auth_pass: '', priv_pass: '', inform: true, base_oid: '' });
    var v = form.v, name = v.name.trim(), token = v.token.trim();
    var KIND = [['email', 'Email (SMTP)'], ['webhook', 'Webhook (signed JSON POST)'], ['ntfy', 'ntfy (push to your phone)'], ['telegram', 'Telegram (a bot)'], ['gotify', 'Gotify (self-hosted push)'], ['whatsapp', 'WhatsApp (Business Cloud API)'],
      ['slack', 'Slack (or Mattermost, Rocket.Chat)'], ['discord', 'Discord'], ['teams', 'Microsoft Teams'], ['google_chat', 'Google Chat'], ['pagerduty', 'PagerDuty (incidents)'], ['snmp_trap', 'SNMP trap (network monitoring)']];
    var CHAT = { slack: 1, discord: 1, teams: 1, google_chat: 1 };
    var HOOK_HELP = {
      slack: 'Slack: Apps › Incoming Webhooks › Add to a channel, then copy the Webhook URL (https://hooks.slack.com/services/…). Mattermost and Rocket.Chat incoming webhooks take the same messages.',
      discord: 'Discord: channel settings › Integrations › Webhooks › New Webhook › Copy Webhook URL.',
      teams: 'Teams: in the channel, ••• › Workflows › “Post to a channel when a webhook request is received”, then copy the address the workflow gives you.',
      google_chat: 'Google Chat: in the space, Apps & integrations › Webhooks › Add webhook, then copy its URL.' };
    function body() {
      switch (v.kind) {
        case 'email': return { kind: 'email', name: name, host: v.host.trim(), port: num(v.port, 587), security: v.security, username: v.username.trim() || null, password: v.password || null, from: v.from.trim() };
        case 'webhook': return { kind: 'webhook', name: name, url: v.url.trim(), secret: v.secret || null };
        case 'ntfy': return { kind: 'ntfy', name: name, server: v.server.trim(), topic: v.topic.trim(), token: token || null };
        case 'gotify': return { kind: 'gotify', name: name, server: v.server.trim(), token: token };
        case 'telegram': return { kind: 'telegram', name: name, chat_id: v.chat_id.trim(), token: token };
        case 'slack': case 'discord': case 'teams': case 'google_chat': return { kind: v.kind, name: name, url: v.url.trim() };
        case 'pagerduty': return { kind: 'pagerduty', name: name, routing_key: v.routing_key.trim(), api_url: v.api_url.trim() || null };
        case 'snmp_trap': return v.version === 'v3'
          ? { kind: 'snmp_trap', name: name, target: v.target.trim(), version: 'v3', user: v.user.trim(), auth: v.auth, privacy: v.privacy, auth_pass: v.auth_pass, priv_pass: v.privacy === 'none' ? null : v.priv_pass, inform: !!v.inform, base_oid: v.base_oid.trim() || null }
          : { kind: 'snmp_trap', name: name, target: v.target.trim(), version: 'v2c', community: v.community.trim(), inform: !!v.inform, base_oid: v.base_oid.trim() || null };
        default: return { kind: 'whatsapp', name: name, phone_number_id: v.phone_number_id.trim(), to: v.to.trim(), template: v.template.trim(), language: v.language.trim() || 'en', token: token };
      }
    }
    function kindChanged(e) { form.put('kind', e.target.value); if (e.target.value === 'gotify' && v.server === 'https://ntfy.sh') form.put('server', ''); if (e.target.value === 'ntfy' && !v.server) form.put('server', 'https://ntfy.sh'); }
    var push = { ntfy: 1, gotify: 1, telegram: 1, whatsapp: 1, slack: 1, discord: 1, teams: 1, google_chat: 1, pagerduty: 1, snmp_trap: 1 }[v.kind];
    return h(A.FormDialog, { title: 'Add a notification channel', icon: 'bell', onClose: p.onClose, submitLabel: 'Add channel',
      onSubmit: function () { return post('/notifications/channels', body()); }, onDone: p.onDone },
      h('div', { className: 'app-grid2' }, h(A.Field, { label: 'Kind', bind: { value: v.kind, onChange: kindChanged }, options: KIND }), h(A.Field, { label: 'Name', placeholder: v.kind === 'email' ? 'mail' : v.kind === 'webhook' ? 'chat-bridge' : v.kind === 'snmp_trap' ? 'nms' : v.kind === 'pagerduty' ? 'on-call' : CHAT[v.kind] ? 'team-chat' : 'phone', bind: form.bind('name') })),
      push ? h('p', { className: 'mb-hint' }, 'Messages go to the channel’s own target, so its routes have no recipients. Its token, address or passphrases are kept in the vault; alerts still go out while it is locked.') : null,
      v.kind === 'ntfy' ? h(F, null,
        h('div', { className: 'app-grid2' },
          h(A.Field, { label: 'ntfy server', placeholder: 'https://ntfy.sh', bind: form.bind('server'), help: 'ntfy.sh, or your own ntfy server.' }),
          h(A.Field, { label: 'Topic', placeholder: 'magpiebox-7f3k2', bind: form.bind('topic'), help: 'Subscribe to this topic in the ntfy app. On ntfy.sh anyone who knows a topic can read it: use a long, unguessable name, or a protected topic with a token.' })),
        h(A.Field, { label: 'Access token (optional)', type: 'password', bind: form.bind('token'), help: 'Only for protected topics (ntfy access tokens start with tk_).' })) : null,
      CHAT[v.kind] ? h(A.Field, { label: 'Webhook URL', type: 'password', placeholder: 'https://…', bind: form.bind('url'), help: HOOK_HELP[v.kind],
        hint: 'Kept in the vault: the address itself is the password. Only its host is shown afterwards.' }) : null,
      v.kind === 'pagerduty' ? h(F, null,
        h(A.Field, { label: 'Integration key', type: 'password', placeholder: '32 letters and digits', bind: form.bind('routing_key'),
          help: 'PagerDuty: Services › your service › Integrations › Add an integration › Events API V2, then copy the Integration Key. Critical events open high-urgency incidents; the same event on the same thing updates one incident instead of opening many.' }),
        h(A.Field, { label: 'Events address (optional)', placeholder: 'https://events.pagerduty.com/v2/enqueue', bind: form.bind('api_url'), hint: 'Only for PagerDuty’s EU service region (https://events.eu.pagerduty.com/v2/enqueue) or a relay.' })) : null,
      v.kind === 'snmp_trap' ? h(F, null,
        h(MB.Alert, { tone: 'info', title: 'Sent with net-snmp' }, 'MagpieBox calls snmptrap from the net-snmp tools (installed with the hub). Load MAGPIEBOX-MIB (/usr/local/share/magpiebox/snmp on the hub) into your network monitor to see the events by name.'),
        h('div', { className: 'app-grid2' },
          h(A.Field, { label: 'Receiver', placeholder: 'nms.example.org or nms.example.org:162', bind: form.bind('target'), help: 'Your trap receiver: Zabbix (snmptrapd + zabbix_trap_receiver), LibreNMS, PRTG, Nagios/Icinga (snmptt), or snmptrapd. UDP port 162 unless you give another.' }),
          h(A.Field, { label: 'SNMP version', bind: form.bind('version'), options: [['v2c', 'v2c (community string)'], ['v3', 'v3 (user, authenticated and encrypted)']] })),
        v.version === 'v3' ? h(F, null,
          h('div', { className: 'app-grid2' },
            h(A.Field, { label: 'User', placeholder: 'magpiebox', bind: form.bind('user') }),
            h(A.Field, { label: 'Authentication', bind: form.bind('auth'), options: [['SHA-256', 'SHA-256'], ['SHA-512', 'SHA-512'], ['SHA', 'SHA-1 (old receivers)']] }),
            h(A.Field, { label: 'Authentication passphrase', type: 'password', bind: form.bind('auth_pass'), hint: 'At least 8 characters.' }),
            h(A.Field, { label: 'Encryption', bind: form.bind('privacy'), options: [['AES', 'AES-128'], ['AES-256', 'AES-256'], ['none', 'None (authenticated only)']] })),
          v.privacy !== 'none' ? h(A.Field, { label: 'Encryption passphrase', type: 'password', bind: form.bind('priv_pass'), hint: 'At least 8 characters.' }) : null)
          : h(A.Field, { label: 'Community', type: 'password', bind: form.bind('community'), hint: 'v2c sends it in the clear: use v3 across networks you do not trust.' }),
        h(A.Check, { label: 'Send informs (acknowledged and retried)', hint: 'Recommended. Plain traps are fire-and-forget; v3 informs also need no engine id set up on the receiver.', bind: form.check('inform') }),
        h(A.Field, { label: 'Base OID (optional)', placeholder: '1.3.6.1.4.1.8072.9999.9999.7', bind: form.bind('base_oid'), hint: 'Only if you moved MAGPIEBOX-MIB under your own enterprise number.' })) : null,
      v.kind === 'gotify' ? h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Gotify server', placeholder: 'https://gotify.example.org', bind: form.bind('server') }),
        h(A.Field, { label: 'Application token', type: 'password', bind: form.bind('token'), help: 'Gotify › Apps › Create application, then copy its token.' })) : null,
      v.kind === 'telegram' ? h('div', { className: 'app-grid2' },
        h(A.Field, { label: 'Bot token', type: 'password', placeholder: '123456:ABC…', bind: form.bind('token'), help: 'Talk to @BotFather in Telegram, send /newbot, and copy the token it gives you.' }),
        h(A.Field, { label: 'Chat id', placeholder: '-1001234567890 or @yourchannel', bind: form.bind('chat_id'), help: 'Add the bot to your group (or start a chat with it), send it a message, then open https://api.telegram.org/bot<token>/getUpdates: the chat id is under "chat".' })) : null,
      v.kind === 'whatsapp' ? h(F, null,
        h(MB.Alert, { tone: 'info', title: 'Needs a WhatsApp Business account' }, 'MagpieBox uses Meta’s official Cloud API, no third-party gateway. In Meta’s developer dashboard: add WhatsApp to an app, note the phone number id, create a permanent access token, and get a message template approved with two body variables: {{1}} for the title and {{2}} for the text.'),
        h('div', { className: 'app-grid2' },
          h(A.Field, { label: 'Phone number id', placeholder: '106540352242922', bind: form.bind('phone_number_id'), help: 'Shown in Meta’s dashboard under WhatsApp › API setup (not the phone number itself).' }),
          h(A.Field, { label: 'Send to', placeholder: '+44 7700 900123', bind: form.bind('to'), help: 'The number that receives the alerts, in international form.' }),
          h(A.Field, { label: 'Template name', placeholder: 'magpiebox_alert', bind: form.bind('template') }),
          h(A.Field, { label: 'Template language', placeholder: 'en', bind: form.bind('language') })),
        h(A.Field, { label: 'Access token', type: 'password', bind: form.bind('token'), help: 'A permanent token of a system user with the whatsapp_business_messaging permission.' })) : null,
      v.kind === 'email' ? h(F, null,
        h('div', { className: 'app-grid2' }, h(A.Field, { label: 'SMTP server', placeholder: 'smtp.example.org', bind: form.bind('host') }), h(A.Field, { label: 'Port', type: 'number', bind: form.bind('port') })),
        h(A.Field, { label: 'Security', bind: form.bind('security'), options: [['start_tls', 'STARTTLS (usually port 587)'], ['tls', 'TLS (usually port 465)'], ['none', 'None (local relay only)']] }),
        h('div', { className: 'app-grid2' }, h(A.Field, { label: 'User (optional)', bind: form.bind('username') }), h(A.Field, { label: 'Password (optional)', type: 'password', bind: form.bind('password'), hint: 'Stored in the vault.' })),
        h(A.Field, { label: 'From address', placeholder: 'magpiebox@example.org', bind: form.bind('from') }))
        : v.kind === 'webhook' ? h(F, null, h(A.Field, { label: 'URL', placeholder: 'https://example.org/hook', bind: form.bind('url') }),
          h(A.Field, { label: 'Signing secret (optional; empty: MagpieBox makes one and shows it once)', type: 'password', bind: form.bind('secret') })) : null);
  }

  /* Heartbeat: an outside monitor's push URL, pinged while the hub is healthy. */
  function Heartbeat() {
    var load = A.useLoad(['/settings/heartbeat']), act = A.useAction(), dlg = A.useDialog(), f = A.useForm({ url: '', every: '5' });
    if (!load.data) return null;
    var hb = load.data['/settings/heartbeat'], admin = A.can('admin');
    return h(MB.BentoCard, { span: 12, icon: 'activity', title: 'Heartbeat', meta: hb.configured ? 'to ' + hb.host + ' every ' + hb.every_minutes + ' min' : 'off',
      actions: h('div', { className: 'mb-row' },
        hb.configured && A.can('operator') ? h(MB.Button, { size: 'sm', icon: 'activity', onClick: function () { act.run(post('/settings/heartbeat/test', {}).then(load.reload)); } }, 'Ping now') : null,
        admin ? h(MB.Button, { size: 'sm', icon: 'settings', onClick: function () { f.replace({ url: '', every: String(hb.every_minutes) }); dlg.show('hb'); } }, hb.configured ? 'Change…' : 'Set up…') : null) },
      h('p', { className: 'mb-t2' }, 'Alerts come from the hub itself, so they cannot tell you when the hub is off or offline. A monitor such as Uptime Kuma, healthchecks.io or Gatus can: give it a push URL here, and it alarms when the pings stop. The hub pings only while it is healthy (vault unlocked, restic usable).'),
      hb.last_result ? h(A.Kv, { items: { 'Last ping': A.dateTime(hb.last_at), Result: hb.last_result } }) : null,
      h(A.ActionResult, { action: act }),
      dlg.open === 'hb' ? h(A.FormDialog, { title: 'Heartbeat', icon: 'activity', onClose: dlg.close, submitLabel: 'Save',
        description: 'Leave the URL empty to turn the heartbeat off. The URL is kept in the vault: it usually contains a token.',
        onSubmit: function () { return A.api('/settings/heartbeat', { method: 'PUT', body: { url: f.v.url.trim() || null, every_minutes: num(f.v.every, 5) } }); }, onDone: function () { dlg.close(); load.reload(); } },
        h(A.Field, { label: 'Push URL', placeholder: 'https://uptime.example.org/api/push/AbC123?status=up', bind: f.bind('url'), help: 'Uptime Kuma: a monitor of type Push. healthchecks.io: the check’s ping URL. Set the monitor to expect a ping a little less often than below.' }),
        h(A.Field, { label: 'Every (minutes)', type: 'number', inputMode: 'numeric', bind: f.bind('every') })) : null);
  }

  /* Remote monitoring: OTLP and syslog push out; /metrics and SNMP are
     polled. Events go to chat apps, PagerDuty and SNMP traps as channels. */
  var LEVELS = [['debug', 'Everything (debug)'], ['info', 'Info and above'], ['warning', 'Warnings and errors'], ['error', 'Errors only']];
  function exporterLine(x) {
    if (!x) return null;
    var bits = [];
    if (x.last_ok_at) bits.push('last sent ' + A.ago(x.last_ok_at));
    bits.push(x.sent + ' sent');
    if (x.dropped) bits.push(x.dropped + ' dropped while the server was away');
    return h(F, null,
      h('p', { className: 'mb-t2' }, bits.join(' · ')),
      x.last_error && (!x.last_ok_at || x.last_error_at > x.last_ok_at) ? h(MB.Alert, { tone: 'warning', title: 'Not reaching the server' }, x.last_error + ' (' + A.ago(x.last_error_at) + ')') : null);
  }
  /* SNMP polling through this machine's snmpd (installed with the hub, off
     until turned on here); a root service applies the change. */
  function SnmpPolling(p) {
    var load = A.useLoad(['/monitoring/snmp-polling']), act = A.useAction(), admin = A.can('admin');
    var f = A.useForm({ user: 'magpiebox', auth: '', priv: '', listen: 'local' }), v = f.v;
    var s = load.data && load.data['/monitoring/snmp-polling'];
    // The root service applies a change within a second or two.
    R.useEffect(function () {
      if (!s || !s.pending) return;
      var t = setTimeout(load.reload, 1500);
      return function () { clearTimeout(t); };
    }, [s]);
    if (!s) return h('p', { className: 'mb-t3' }, load.error ? String(load.error.message || load.error) : 'Loading…');
    function send(body, done) { act.run(put('/monitoring/snmp-polling', body).then(function (r) { f.put('auth', ''); f.put('priv', ''); load.reload(); return r; }), done); }
    var on = s.state === 'on';
    var tone = s.state === 'error' ? 'danger' : on ? 'good' : 'info';
    return h(F, null,
      !s.available ? h(MB.Alert, { tone: 'warning', title: 'SNMP polling cannot be turned on here' }, s.why_not)
        : h(MB.Alert, { tone: s.pending ? 'info' : tone, title: s.pending ? 'Applying…' : on ? 'SNMP polling is on' : s.state === 'error' ? 'SNMP polling could not be turned on' : 'SNMP polling is off' },
          s.pending ? 'The change is being applied on the hub.' : (s.message || 'snmpd is installed and waits to be turned on.')),
      s.available && admin ? h(F, null,
        h('div', { className: 'app-grid2' },
          h(A.Field, { label: 'SNMP v3 user', bind: f.bind('user'), hint: 'Letters, digits, - and _.' }),
          h(A.Field, { label: 'Answer on', bind: f.bind('listen'), options: [['local', 'This hub only (127.0.0.1, for a monitor on this machine)'], ['all', 'Every interface (UDP port 161)']] })),
        h('div', { className: 'app-grid2' },
          h(A.Field, { label: 'Authentication password (SHA-256)', type: 'password', autoComplete: 'new-password', bind: f.bind('auth'), hint: '8 to 64 characters: letters, digits and ._~!@#%^*+=:,/-' }),
          h(A.Field, { label: 'Privacy password (AES)', type: 'password', autoComplete: 'new-password', bind: f.bind('priv'), hint: 'A different one. Type both into your monitor too: MagpieBox does not show them again.' })),
        h('div', { className: 'app-actions' },
          h(MB.Button, { variant: 'primary', icon: 'check', disabled: act.state.busy || s.pending || !v.auth || !v.priv, onClick: function () { send({ on: true, user: v.user.trim(), listen: v.listen, auth_password: v.auth, priv_password: v.priv }, on ? 'SNMP settings sent' : 'Turning SNMP polling on'); } }, on ? 'Apply' : 'Turn SNMP polling on'),
          on ? h(MB.Button, { variant: 'ghost', disabled: act.state.busy || s.pending, onClick: function () { send({ on: false }, 'Turning SNMP polling off'); } }, 'Turn off') : null),
        h(A.ActionResult, { action: act })) : null,
      h('p', { className: 'mb-t3' }, 'Only SNMP v3 with authentication and privacy. snmpd then answers only for the system group and the MagpieBox tree (', h('code', null, '.' + p.base), '), with a read-only token of this hub; the distribution’s defaults (community “public”) are not used. Check from your monitor: ',
        h('code', null, 'snmpwalk -v3 -l authPriv -u ' + (s.user || v.user || 'magpiebox') + ' -a SHA-256 -A … -x AES -X … <hub> .' + p.base)));
  }

  function Monitoring() {
    var load = A.useLoad(['/monitoring']), act = A.useAction();
    var f = A.useForm({});
    var st = R.useState(false), ready = st[0], setReady = st[1];
    var m = load.data && load.data['/monitoring'];
    R.useEffect(function () {
      if (!m || ready) return;
      var o = m.settings.otlp, y = m.settings.syslog;
      f.replace({ o_on: o.enabled, o_url: o.endpoint, o_logs: o.logs, o_metrics: o.metrics, o_traces: o.traces, o_hub: o.hub_logs, o_level: o.min_level, o_every: String(o.interval_seconds), o_headers: '', o_clear: false,
        y_on: y.enabled, y_host: y.host, y_port: y.port ? String(y.port) : '', y_tr: y.transport, y_fac: y.facility, y_hub: y.hub_logs, y_level: y.min_level, y_ca: y.ca_pem || '' });
      setReady(true);
    }, [m, ready]);
    if (!m || !ready) return h(MB.BentoCard, Object.assign({ span: 12, title: 'Remote monitoring' }, A.cardState(load)));
    var v = f.v, admin = A.can('admin');
    function save() {
      var body = { settings: {
        otlp: { enabled: !!v.o_on, endpoint: v.o_url.trim(), logs: !!v.o_logs, metrics: !!v.o_metrics, traces: !!v.o_traces, hub_logs: !!v.o_hub, min_level: v.o_level, interval_seconds: num(v.o_every, 60) },
        syslog: { enabled: !!v.y_on, host: v.y_host.trim(), port: num(v.y_port, 0), transport: v.y_tr, facility: v.y_fac, hub_logs: !!v.y_hub, min_level: v.y_level, ca_pem: v.y_tr === 'tls' && v.y_ca.trim() ? v.y_ca.trim() : null } } };
      if (v.o_clear) body.otlp_headers = ''; else if (v.o_headers.trim()) body.otlp_headers = v.o_headers;
      act.run(A.api('/monitoring', { method: 'PUT', body: body }).then(function () { setReady(false); load.reload(); }), 'Saved. The exporters use the new settings now.');
    }
    var origin = location.origin;
    var scrape = ['scrape_configs:', '  - job_name: magpiebox', '    scheme: ' + location.protocol.replace(':', ''), '    static_configs:', "      - targets: ['" + location.host + "']"]
      .concat(m.metrics_token_required ? ['    authorization:', '      credentials_file: /etc/prometheus/magpiebox.token'] : []).join('\n');
    var snmpd = 'pass_persist .' + m.snmp_base_oid + ' /usr/local/bin/mbctl --config /var/lib/snmp/magpiebox.json snmp-pass';
    var login = 'sudo -u Debian-snmp /usr/local/bin/mbctl --config /var/lib/snmp/magpiebox.json login --hub ' + origin + ' -u monitor';
    var dis = !admin;
    return h(F, null,
      h(MB.BentoCard, { span: 12, icon: 'cloud', title: 'OpenTelemetry (OTLP)', meta: m.settings.otlp.enabled ? 'on · ' + m.settings.otlp.endpoint : 'off' },
        h('p', { className: 'mb-t2' }, 'Sends logs, metrics and traces to an OpenTelemetry Collector or any OTLP/HTTP backend: Grafana Cloud or Alloy, Datadog, New Relic, Honeycomb, Elastic, SigNoz, Uptrace, Dynatrace. Logs are the hub’s events and log lines; each finished job is a trace span; metrics are the same figures as /metrics.'),
        exporterLine(m.settings.otlp.enabled ? m.status.otlp : null),
        h('div', { className: 'app-form' },
          h(A.Check, { label: 'Send to an OTLP endpoint', bind: Object.assign(f.check('o_on'), { disabled: dis }) }),
          h('div', { className: 'app-grid2' },
            h(A.Field, { label: 'Endpoint', placeholder: 'http://otel-collector.example.org:4318', bind: f.bind('o_url'), disabled: dis, help: 'The OTLP/HTTP base address, without /v1/…: MagpieBox adds /v1/logs, /v1/metrics and /v1/traces. Port 4318 on a collector. Bodies are JSON (the protocol’s standard JSON encoding).' }),
            h(A.Field, { label: 'Send metrics every (seconds)', type: 'number', bind: f.bind('o_every'), disabled: dis })),
          h('div', { className: 'app-grid2' },
            h(A.Check, { label: 'Logs', hint: 'Events, and the hub’s log lines if ticked below.', bind: Object.assign(f.check('o_logs'), { disabled: dis }) }),
            h(A.Check, { label: 'Metrics', bind: Object.assign(f.check('o_metrics'), { disabled: dis }) }),
            h(A.Check, { label: 'Traces', hint: 'One span per finished backup, restore, check…', bind: Object.assign(f.check('o_traces'), { disabled: dis }) }),
            h(A.Check, { label: 'Include the hub’s log lines', hint: 'Not only events: what the service writes to its journal.', bind: Object.assign(f.check('o_hub'), { disabled: dis }) })),
          h(A.Field, { label: 'Least serious to send', options: LEVELS, bind: f.bind('o_level'), disabled: dis }),
          h(A.Field, { label: m.otlp_headers_set ? 'Headers (stored; type new ones to replace them)' : 'Headers (optional)', multiline: true, rows: 2, placeholder: 'Authorization: Bearer <token>\nx-api-key: <key>', bind: f.bind('o_headers'), disabled: dis,
            hint: 'One “Name: value” per line, e.g. the API key your backend asks for. Kept in the vault and never shown again.' }),
          m.otlp_headers_set ? h(A.Check, { label: 'Remove the stored headers', bind: Object.assign(f.check('o_clear'), { disabled: dis }) }) : null)),
      h(MB.BentoCard, { span: 12, icon: 'logs', title: 'Syslog', meta: m.settings.syslog.enabled ? 'on · ' + m.settings.syslog.host + ' (' + m.settings.syslog.transport.toUpperCase() + ')' : 'off' },
        h('p', { className: 'mb-t2' }, 'Sends events and log lines as RFC 5424 syslog to a log server: rsyslog, syslog-ng, Graylog, Splunk, a SIEM such as Wazuh or Elastic, or a NAS’s log center.'),
        exporterLine(m.settings.syslog.enabled ? m.status.syslog : null),
        h('div', { className: 'app-form' },
          h(A.Check, { label: 'Send to a syslog server', bind: Object.assign(f.check('y_on'), { disabled: dis }) }),
          h('div', { className: 'app-grid2' },
            h(A.Field, { label: 'Server', placeholder: 'logs.example.org', bind: f.bind('y_host'), disabled: dis }),
            h(A.Field, { label: 'Port (empty: 514, or 6514 for TLS)', type: 'number', bind: f.bind('y_port'), disabled: dis }),
            h(A.Field, { label: 'Transport', options: [['udp', 'UDP'], ['tcp', 'TCP'], ['tls', 'TLS (encrypted, RFC 5425)']], bind: f.bind('y_tr'), disabled: dis }),
            h(A.Field, { label: 'Facility', options: ['local0', 'local1', 'local2', 'local3', 'local4', 'local5', 'local6', 'local7', 'daemon', 'user'].map(function (x) { return [x, x]; }), bind: f.bind('y_fac'), disabled: dis })),
          h(A.Field, { label: 'Least serious to send', options: LEVELS, bind: f.bind('y_level'), disabled: dis }),
          h(A.Check, { label: 'Include the hub’s log lines', hint: 'Not only events.', bind: Object.assign(f.check('y_hub'), { disabled: dis }) }),
          v.y_tr === 'tls' ? h(A.Field, { label: 'CA certificate (optional)', multiline: true, rows: 3, placeholder: '-----BEGIN CERTIFICATE-----', bind: f.bind('y_ca'), disabled: dis, hint: 'For a server whose certificate this machine does not trust yet (your own CA). Its name must match the server above.' }) : null)),
      admin ? h('div', { className: 'mb-span-12' }, h('div', { className: 'mb-row' }, h(MB.Button, { variant: 'primary', icon: 'check', onClick: save, disabled: act.state.busy }, 'Save monitoring settings')), h(A.ActionResult, { action: act })) : null,
      h(MB.BentoCard, { span: 6, icon: 'overview', title: 'Prometheus and OpenMetrics' },
        h('p', { className: 'mb-t2' }, 'Scrapers pull ' + origin + '/metrics: Prometheus text by default, OpenMetrics 1.0 when the scraper asks for it (Prometheus, VictoriaMetrics, Grafana Alloy, Zabbix, Datadog, Netdata all can).' +
          (m.metrics_token_required ? ' It needs an API token of a Viewer (Settings › Users), sent as a Bearer token.' : ' It is open to anyone who can reach the hub ([metrics] public = true).')),
        h('pre', { className: 'app-tool-out' }, scrape), h(CopyButton, { text: scrape }),
        h('p', { className: 'mb-hint' }, 'A ready Grafana dashboard and alert rules are in /usr/local/share/magpiebox/grafana and …/prometheus.')),
      h(MB.BentoCard, { span: 6, icon: 'server', title: 'SNMP' },
        h('p', { className: 'mb-t2' }, 'Polling: this machine’s snmpd (net-snmp) answers for MagpieBox. It is installed with the hub and stays off until you turn it on here.'),
        h(SnmpPolling, { base: m.snmp_base_oid }),
        h('details', null, h('summary', { className: 'mb-t3' }, 'Set up snmpd by hand instead (other SNMP versions, another machine)'),
          h('p', { className: 'mb-t3' }, 'Log a read-only user in for snmpd, add this line to its configuration and restart it:'),
          h('pre', { className: 'app-tool-out' }, login + '\n\n# /etc/snmp/snmpd.conf\n' + snmpd), h(CopyButton, { text: snmpd })),
        h('p', { className: 'mb-t2' }, 'Traps: add an “SNMP trap” channel under Channels and route events to it. The MIB is /usr/local/share/magpiebox/snmp/MAGPIEBOX-MIB.txt. It sits under ' + m.snmp_base_oid + ' (net-snmp’s experimental arc); a site with its own enterprise number can move it.')));
  }
  window.MBPages.notifications = function Notifications(p) {
    var load = A.useLoad(['/notifications/channels', '/notifications/recipients', '/notifications/routes', '/notifications/deliveries']), act = A.useAction(), dlg = A.useDialog();
    var sec = R.useState(null), secret = sec[0], setSecret = sec[1];
    var rf = A.useForm({ name: '', email: '', role: 'operator' }), tf = A.useForm({ event_pattern: '*', min_severity: 'warning', channel_id: '', recipient_id: '' });
    if (!load.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Notifications' }, A.cardState(load))));
    var ch = load.data['/notifications/channels'] || [], rc = load.data['/notifications/recipients'] || [], rt = load.data['/notifications/routes'] || [], dl = load.data['/notifications/deliveries'] || [];
    var admin = A.can('admin'), op = A.can('operator');
    var tab = ['channels', 'routes', 'recipients', 'log', 'heartbeat', 'monitoring'].indexOf(p.route.id) >= 0 ? p.route.id : 'channels';
    var sent = dl.filter(function (d) { return d.state === 'sent'; }).length, failedN = dl.filter(function (d) { return d.state === 'failed' || d.state === 'gave_up'; }).length;
    var tone = { sent: 'succeeded', pending: 'queued', failed: 'failed', gave_up: 'failed' };
    function remove(path, text) { act.run(del(path).then(load.reload), text); }
    function target(c) {
      var x = c.config || {};
      switch (c.kind) {
        case 'email': return (x.host || '') + ':' + (x.port || '') + ' · from ' + (x.from || '');
        case 'ntfy': return (x.server || '') + '/' + (x.topic || '');
        case 'gotify': return x.server || '';
        case 'telegram': return 'chat ' + (x.chat_id || '');
        case 'whatsapp': return '+' + (x.to || '') + ' · ' + (x.template || '');
        case 'slack': case 'discord': case 'teams': case 'google_chat': return x.host || '';
        case 'pagerduty': return x.api_url || 'events.pagerduty.com';
        case 'snmp_trap': return (x.target || '') + ' · SNMP ' + (x.version || '') + (x.inform ? ' informs' : ' traps');
        default: return x.url || '';
      }
    }
    var kindOf = function (id) { return (ch.filter(function (c) { return c.id === id; })[0] || {}).kind; };
    return h(MB.BentoGrid, null,
      h(A.Tiles, null,
        h(A.Tile, { href: '#notifications/channels', icon: 'bell', tone: ch.length ? 'good' : 'warning', value: String(ch.length), label: 'Channels', sub: ch.length ? ch.map(function (c) { return c.kind; }).filter(function (k, i, x) { return x.indexOf(k) === i; }).join(', ') : 'add one to get messages' }),
        h(A.Tile, { href: '#notifications/routes', icon: 'link', tone: rt.length ? null : 'warning', value: String(rt.length), label: 'Routes', sub: 'which events go where' }),
        h(A.Tile, { href: '#notifications/log', ring: dl.length ? sent / dl.length : 0, ringLabel: sent + ' of ' + dl.length + ' messages sent', tone: failedN ? 'warning' : 'good', value: String(sent), label: 'Messages sent', sub: failedN ? failedN + ' failed' : dl.length ? 'none failed' : 'none yet' }),
        h(A.Tile, { href: '#notifications/heartbeat', icon: 'activity', value: 'Heartbeat', label: 'Outside monitor', sub: 'pinged while the hub is healthy' })),
      h(A.Tabs, { base: 'notifications', active: tab, label: 'Notification sections', tabs: [
        { id: 'channels', label: 'Channels', icon: 'bell' },
        { id: 'routes', label: 'Routes', icon: 'link' },
        { id: 'recipients', label: 'Recipients', icon: 'user' },
        { id: 'log', label: 'Delivery log', icon: 'logs', count: failedN ? String(failedN) : null, tone: 'warning', countLabel: 'failed' },
        { id: 'heartbeat', label: 'Heartbeat', icon: 'activity' },
        { id: 'monitoring', label: 'Remote monitoring', icon: 'server' }] }),
      h('div', { className: 'mb-span-12' }, h(A.ActionResult, { action: act })),
      tab === 'channels' ? h(MB.BentoCard, { span: 12, flush: true, icon: 'bell', title: 'Channels', meta: 'how messages are sent', actions: admin ? h(MB.Button, { size: 'sm', icon: 'plus-circle', onClick: function () { dlg.show('channel'); } }, 'Add channel') : null },
        h(A.Table, { cols: ['Name', 'Kind', 'Target', ''], empty: 'No channels: nothing is sent.', rows: ch.map(function (c) {
          return h('tr', { key: c.id }, h('td', null, h('b', null, c.name)), h('td', null, c.kind), h('td', { className: 'mb-mono' }, target(c)), h('td', { className: 'r' }, admin ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', onClick: function () { dlg.show({ del: c }); } }, 'Remove') : null));
        }) })) : null,
      tab === 'recipients' ? h(MB.BentoCard, { span: 12, flush: true, icon: 'user', title: 'Recipients', meta: 'who gets them', actions: admin ? h(MB.Button, { size: 'sm', icon: 'plus-circle', onClick: function () { rf.replace({ name: '', email: '', role: 'operator' }); dlg.show('recipient'); } }, 'Add recipient') : null },
        h(A.Table, { cols: ['Name', 'Address', 'Role', ''], empty: 'No recipients.', rows: rc.map(function (r) {
          return h('tr', { key: r.id }, h('td', null, r.name), h('td', { className: 'mb-mono' }, r.email), h('td', null, r.role), h('td', { className: 'r' }, admin ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', onClick: function () { remove('/notifications/recipients/' + r.id, 'Recipient removed'); } }, 'Remove') : null));
        }) })) : null,
      tab === 'routes' ? h(MB.BentoCard, { span: 12, flush: true, icon: 'link', title: 'Routes', meta: 'which events go where',
        actions: h('div', { className: 'mb-row' }, op ? h(MB.Button, { size: 'sm', icon: 'bell', onClick: function () { act.run(post('/events/test', {}).then(load.reload), 'Test event sent through every matching route'); } }, 'Send test') : null,
          admin ? h(MB.Button, { size: 'sm', icon: 'plus-circle', disabled: !ch.length, onClick: function () { tf.replace({ event_pattern: '*', min_severity: 'warning', channel_id: ch[0].id, recipient_id: '' }); dlg.show('route'); } }, 'Add route') : null) },
        h(A.Table, { cols: ['Events', 'Severity', 'Channel', 'Recipient', ''], empty: 'No routes: events are recorded but not sent.', rows: rt.map(function (r) {
          return h('tr', { key: r.id }, h('td', { className: 'mb-mono' }, r.event_pattern), h('td', null, r.min_severity + ' and above'), h('td', null, r.channel_name), h('td', null, r.recipient_name || 'all recipients'), h('td', { className: 'r' }, admin ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', onClick: function () { remove('/notifications/routes/' + r.id, 'Route removed'); } }, 'Remove') : null));
        }) })) : null,
      tab === 'heartbeat' ? h(Heartbeat, null) : null,
      tab === 'monitoring' ? h(Monitoring, null) : null,
      tab === 'log' ? h(MB.BentoCard, { span: 12, flush: true, icon: 'logs', title: 'Delivery log', meta: dl.length + ' latest' },
        h(A.Table, { cols: ['Updated (UTC)', 'Event', 'Channel', 'Recipient', 'Status', 'Attempts', 'Last error'], empty: 'Nothing sent yet.', rows: dl.slice(0, 100).map(function (d) {
          return h('tr', { key: d.id }, h('td', { className: 'mb-mono' }, A.dateTime(d.updated_at)), h('td', { className: 'mb-mono' }, d.event_type), h('td', null, d.channel_name), h('td', { className: 'mb-mono' }, d.recipient),
            h('td', null, h(MB.Badge, { kind: 'job', state: tone[d.status] || 'queued', label: d.status.replace('_', ' ') })), h('td', { className: 'mb-mono' }, d.attempts), h('td', { className: 'mb-t3' }, d.last_error || ''));
        }) })) : null,
      dlg.open === 'channel' ? h(ChannelDialog, { onClose: dlg.close, onDone: function (r) { dlg.close(); load.reload(); if (r && r.generated_secret) setSecret(r.generated_secret); } }) : null,
      dlg.open === 'recipient' ? h(A.FormDialog, { title: 'Add a recipient', icon: 'user', onClose: dlg.close, submitLabel: 'Add recipient', onSubmit: function () { return post('/notifications/recipients', { name: rf.v.name.trim(), email: rf.v.email.trim(), role: rf.v.role }); }, onDone: function () { dlg.close(); load.reload(); } },
        h(A.Field, { label: 'Name', bind: rf.bind('name') }), h(A.Field, { label: 'Email address', type: 'email', bind: rf.bind('email') }),
        h(A.Field, { label: 'Role', bind: rf.bind('role'), options: [['admin', 'Admin'], ['operator', 'Operator'], ['viewer', 'Viewer']] })) : null,
      dlg.open === 'route' ? h(A.FormDialog, { title: 'Add a route', icon: 'link', onClose: dlg.close, submitLabel: 'Add route', onSubmit: function () { return post('/notifications/routes', { event_pattern: tf.v.event_pattern.trim() || '*', min_severity: tf.v.min_severity, channel_id: tf.v.channel_id, recipient_id: tf.v.recipient_id || null }); }, onDone: function () { dlg.close(); load.reload(); } },
        h(A.Field, { label: 'Events', placeholder: '*', hint: 'An event type such as job.failed, a group such as disk.*, or * for all.', bind: tf.bind('event_pattern') }),
        h(A.Field, { label: 'Severity', bind: tf.bind('min_severity'), options: SEVERITIES }),
        h(A.Field, { label: 'Channel', bind: tf.bind('channel_id'), options: ch.map(function (c) { return [c.id, c.name + ' (' + c.kind + ')']; }) }),
        kindOf(tf.v.channel_id) === 'email' ? h(A.Field, { label: 'Recipient', bind: tf.bind('recipient_id'), options: [['', 'All recipients']].concat(rc.map(function (r) { return [r.id, r.name + ' <' + r.email + '>']; })) }) : null) : null,
      dlg.open && dlg.open.del ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Remove channel ' + dlg.open.del.name + '?', description: 'Its routes are removed too; nothing more is sent through it.', details: { Channel: dlg.open.del.name + ' · ' + dlg.open.del.kind }, confirmText: 'remove ' + dlg.open.del.name, actionLabel: 'Remove channel', onCancel: dlg.close, onConfirm: function () { var c = dlg.open.del; dlg.close(); remove('/notifications/channels/' + c.id, 'Channel removed'); } }) : null,
      secret ? h(A.SecretOnce, { title: 'Webhook signing secret', secret: secret, note: 'Your receiver checks X-MB-Signature (HMAC-SHA256 of the body) with this secret. It is shown only now.', onClose: function () { setSecret(null); } }) : null);
  };

  /* ------------------------------------------------------------ settings */
  function Account(p) {
    var me = A.me() || {}, user = me.user, act = A.useAction(), dlg = A.useDialog();
    var pw = A.useForm({ current: '', new: '', new2: '' }), tc = A.useForm({ code: '', password: '' });
    var en = R.useState(null), enrol = en[0], setEnrol = en[1];
    if (!user) return h('p', { className: 'mb-t2' }, 'Signed in with an API token (' + me.actor + ').');
    return h(F, null,
      h(A.Kv, { items: { User: user.username, Role: me.effective_role, 'Two-factor': user.totp_enabled ? 'on' : 'off', 'Member since': A.date(user.created_at) } }),
      h(A.ActionResult, { action: act }),
      h('div', { className: 'app-actions' },
        h(MB.Button, { icon: 'key', onClick: function () { pw.replace({ current: '', new: '', new2: '' }); dlg.show('pw'); } }, 'Change password'),
        user.totp_enabled ? h(MB.Button, { variant: 'ghost', icon: 'shield-alert', onClick: function () { tc.replace({ code: '', password: '' }); dlg.show('totp-off'); } }, 'Turn off two-factor')
          : h(MB.Button, { icon: 'shield-check', onClick: function () { act.run(post('/account/totp/start').then(function (r) { tc.replace({ code: '', password: '' }); setEnrol(r); })); } }, 'Turn on two-factor')),
      dlg.open === 'pw' ? h(A.FormDialog, { title: 'Change your password', icon: 'key', onClose: dlg.close, submitLabel: 'Change password', disabled: !pw.v.new || pw.v.new !== pw.v.new2,
        description: 'You are signed out everywhere afterwards and sign in with the new password.',
        onSubmit: function () { return post('/account/password', { current: pw.v.current, new: pw.v.new }); }, onDone: function () { location.href = '/login?msg=Password%20changed.%20Sign%20in%20again.'; } },
        h(A.Field, { label: 'Current password', type: 'password', autoComplete: 'current-password', bind: pw.bind('current') }),
        h(A.Field, { label: 'New password', type: 'password', autoComplete: 'new-password', hint: 'At least 12 characters.', bind: pw.bind('new') }),
        h(A.Field, { label: 'Repeat new password', type: 'password', autoComplete: 'new-password', hint: pw.v.new2 && pw.v.new !== pw.v.new2 ? 'The passwords do not match.' : undefined, bind: pw.bind('new2') })) : null,
      enrol ? h(A.FormDialog, { title: 'Turn on two-factor sign-in', icon: 'shield-check', onClose: function () { setEnrol(null); }, submitLabel: 'Turn on',
        onSubmit: function () { return post('/account/totp/confirm', { sealed: enrol.sealed, code: tc.v.code.trim() }); }, onDone: function () { setEnrol(null); A.loadMe().then(p.reload); } },
        h('p', { className: 'mb-t2' }, '1. Open an authenticator app on your phone: Microsoft Authenticator, Google Authenticator, Aegis, 2FAS, or your password manager (1Password, Bitwarden, …).'),
        h('p', { className: 'mb-t2' }, '2. Add an account and scan this QR code (in Microsoft Authenticator: + › Other account).'),
        enrol.qr_svg ? h('img', { className: 'app-qr', alt: 'QR code for your authenticator app', src: 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(enrol.qr_svg) }) : null,
        h('details', { className: 'app-help-block' }, h('summary', { className: 'app-help-link' }, 'Cannot scan? Enter the key by hand'),
          h('div', { className: 'app-help', role: 'note' }, 'In the app choose "Enter code manually" (Microsoft Authenticator: Other account › Or enter code manually). Account name: anything, e.g. MagpieBox. Key:'),
          h('div', { className: 'app-secret mb-mono' }, enrol.secret),
          h(MB.Button, { size: 'sm', icon: 'link', onClick: function () { try { navigator.clipboard.writeText(enrol.secret); } catch (e) { /* select it by hand */ } } }, 'Copy the key'),
          enrol.uri ? h('a', { href: enrol.uri, className: 'mb-hint' }, 'On this phone? Open it in the authenticator app') : null),
        h('p', { className: 'mb-t2' }, '3. Type the 6-digit code the app now shows for MagpieBox. A new code appears every 30 seconds.'),
        h(A.Field, { label: '6-digit code', inputMode: 'numeric', autoComplete: 'one-time-code', bind: tc.bind('code') })) : null,
      dlg.open === 'totp-off' ? h(A.FormDialog, { title: 'Turn off two-factor sign-in', icon: 'shield-alert', danger: true, onClose: dlg.close, submitLabel: 'Turn off',
        disabled: !tc.v.password || !tc.v.code.trim(),
        description: 'You need your password and a current code from your authenticator app.',
        onSubmit: function () { return post('/account/totp/disable', { password: tc.v.password, code: tc.v.code.trim() }); }, onDone: function () { dlg.close(); A.loadMe().then(p.reload); } },
        h(A.Field, { label: 'Your password', type: 'password', autoComplete: 'current-password', bind: tc.bind('password') }),
        h(A.Field, { label: '6-digit code', inputMode: 'numeric', autoComplete: 'one-time-code', bind: tc.bind('code') })) : null);
  }

  function Tokens() {
    var load = A.useLoad(['/account/tokens']), act = A.useAction(), dlg = A.useDialog(), f = A.useForm({ name: '', role: 'viewer', expires_days: '90' });
    var sec = R.useState(null), secret = sec[0], setSecret = sec[1];
    if (!load.data) return h('div', A.cardState(load));
    var roles = [['viewer', 'Viewer (read-only)']].concat(A.can('operator') ? [['operator', 'Operator']] : []).concat(A.can('admin') ? [['admin', 'Admin']] : []);
    return h(F, null,
      h(A.ActionResult, { action: act }),
      h(A.Table, { cols: ['Name', 'Role', 'Created', 'Last used', 'Expires', ''], empty: 'No API tokens.', rows: (load.data['/account/tokens'] || []).map(function (t) {
        return h('tr', { key: t.id }, h('td', null, h('b', null, t.name)), h('td', null, t.role), h('td', { className: 'mb-mono' }, A.date(t.created_at)), h('td', { className: 'mb-mono' }, t.last_used_at ? A.ago(t.last_used_at) : 'never'), h('td', { className: 'mb-mono' }, t.expires_at ? A.date(t.expires_at) : 'never'),
          h('td', { className: 'r' }, h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', onClick: function () { act.run(post('/account/tokens/' + t.id + '/revoke').then(load.reload), 'Token revoked'); } }, 'Revoke')));
      }) }),
      h('div', { className: 'app-actions', style: { padding: '0 16px 16px' } }, h(MB.Button, { size: 'sm', icon: 'plus-circle', onClick: function () { f.replace({ name: '', role: 'viewer', expires_days: '90' }); dlg.show('new'); } }, 'Create token')),
      dlg.open === 'new' ? h(A.FormDialog, { title: 'Create an API token', icon: 'key', onClose: dlg.close, submitLabel: 'Create token', description: 'For scripts and mbctl: send it as Authorization: Bearer <token>.',
        onSubmit: function () { return post('/account/tokens', { name: f.v.name.trim(), role: f.v.role, expires_days: String(f.v.expires_days).trim() ? num(f.v.expires_days, 90) : null }); },
        onDone: function (r) { dlg.close(); load.reload(); setSecret(r.secret); } },
        h(A.Field, { label: 'Name', placeholder: 'e.g. monitoring', bind: f.bind('name') }),
        h(A.Field, { label: 'Role', bind: f.bind('role'), options: roles, hint: 'Never more than your own role.' }),
        h(A.Field, { label: 'Expires after (days; empty: never)', type: 'number', bind: f.bind('expires_days') })) : null,
      secret ? h(A.SecretOnce, { title: 'API token created', secret: secret, onClose: function () { setSecret(null); } }) : null);
  }

  function Users() {
    var load = A.useLoad(['/users']), act = A.useAction(), dlg = A.useDialog(), f = A.useForm({ username: '', password: '', role: 'operator' });
    if (!load.data) return h('div', A.cardState(load));
    var me = (A.me() || {}).user || {};
    return h(F, null,
      h(A.ActionResult, { action: act }),
      h(A.Table, { cols: ['User', 'Role', 'Two-factor', 'Status', ''], rows: (load.data['/users'] || []).map(function (u) {
        return h('tr', { key: u.id }, h('td', null, h('b', null, u.username)), h('td', null, u.role), h('td', null, u.totp_enabled ? 'on' : 'off'),
          h('td', null, h(MB.Badge, { kind: 'health', state: u.disabled ? 'unknown' : 'healthy', label: u.disabled ? 'Disabled' : 'Active' })),
          h('td', { className: 'r' }, u.id === me.id ? h('span', { className: 'mb-t3' }, 'you') : h(MB.Button, { size: 'sm', variant: 'ghost', icon: u.disabled ? 'check' : 'ban', onClick: function () { act.run(post('/users/' + u.id + '/' + (u.disabled ? 'enable' : 'disable')).then(load.reload), u.username + (u.disabled ? ' enabled' : ' disabled')); } }, u.disabled ? 'Enable' : 'Disable')));
      }) }),
      h('div', { className: 'app-actions', style: { padding: '0 16px 16px' } }, h(MB.Button, { size: 'sm', icon: 'plus-circle', onClick: function () { f.replace({ username: '', password: '', role: 'operator' }); dlg.show('new'); } }, 'Add user')),
      dlg.open === 'new' ? h(A.FormDialog, { title: 'Add a user', icon: 'user', onClose: dlg.close, submitLabel: 'Add user', onSubmit: function () { return post('/users', { username: f.v.username.trim(), password: f.v.password, role: f.v.role }); }, onDone: function () { dlg.close(); load.reload(); } },
        h(A.Field, { label: 'Username', bind: f.bind('username') }),
        h(A.Field, { label: 'Password', type: 'password', autoComplete: 'new-password', hint: 'At least 12 characters. They can change it after signing in.', bind: f.bind('password') }),
        h(A.Field, { label: 'Role', bind: f.bind('role'), options: [['viewer', 'Viewer: read-only'], ['operator', 'Operator: run backups, restores, eject'], ['admin', 'Admin: everything']] })) : null);
  }

  function Vault(p) {
    var st = p.status, act = A.useAction(), dlg = A.useDialog(), f = A.useForm({ passphrase: '', current: '', new: '', new2: '' }), admin = A.can('admin');
    if (!st) return null;
    var locked = st.vault !== 'unlocked';
    return h(F, null,
      h('div', { className: 'mb-row' }, h(MB.Badge, { kind: 'health', state: locked ? 'down' : 'healthy', label: locked ? 'Locked' : 'Unlocked' })),
      h('p', { className: 'mb-t2' }, 'Every password, key and token is encrypted in the vault and never shown again.'),
      h(A.Kv, { items: { State: st.vault, 'After a reboot': st.vault_mode === 'auto_unlock' ? 'unlocks automatically (key file)' : st.vault_mode === 'passphrase_only' ? 'asks for the passphrase' : '—' } }),
      h(A.ActionResult, { action: act }),
      admin ? h('div', { className: 'app-actions' },
        locked ? h(MB.Button, { variant: 'primary', icon: 'key', onClick: function () { f.replace({ passphrase: '' }); dlg.show('unlock'); } }, 'Unlock') : h(MB.Button, { icon: 'key', onClick: function () { dlg.show('lock'); } }, 'Lock'),
        !locked ? h(MB.Button, { icon: 'settings', onClick: function () { dlg.show('mode'); } }, 'After a reboot…') : null,
        !locked ? h(MB.Button, { variant: 'ghost', icon: 'key', onClick: function () { f.replace({ current: '', new: '', new2: '' }); dlg.show('pass'); } }, 'Change passphrase') : null) : null,
      dlg.open === 'unlock' ? h(A.FormDialog, { title: 'Unlock the vault', icon: 'key', onClose: dlg.close, submitLabel: 'Unlock', onSubmit: function () { return post('/vault/unlock', { passphrase: f.v.passphrase }); }, onDone: function () { dlg.close(); p.reload(); } },
        h(A.Field, { label: 'Vault passphrase', type: 'password', bind: f.bind('passphrase') })) : null,
      dlg.open === 'lock' ? h(MB.ConfirmDialog, { icon: 'key', title: 'Lock the vault?', description: 'Backups, restores and notifications that need a secret stop until an admin unlocks it with the passphrase.', details: { Mode: st.vault_mode || '—' }, impact: 'Scheduled backups will fail while it is locked.', confirmText: 'lock', actionLabel: 'Lock vault', onCancel: dlg.close, onConfirm: function () { dlg.close(); act.run(post('/vault/lock').then(p.reload), 'Vault locked'); } }) : null,
      dlg.open === 'mode' ? h(ModeDialog, { current: st.vault_mode, onClose: dlg.close, onDone: function () { dlg.close(); p.reload(); } }) : null,
      dlg.open === 'pass' ? h(A.FormDialog, { title: 'Change the vault passphrase', icon: 'key', onClose: dlg.close, submitLabel: 'Change passphrase', disabled: !f.v.new || f.v.new !== f.v.new2,
        description: 'The passphrase is also your recovery key. Update your offline copy afterwards.',
        onSubmit: function () { return post('/vault/passphrase', { current: f.v.current, new: f.v.new }); }, onDone: function () { dlg.close(); act.run(Promise.resolve(), 'Passphrase changed. Update your offline recovery copy.'); } },
        h(A.Field, { label: 'Current passphrase', type: 'password', bind: f.bind('current') }),
        h(A.Field, { label: 'New passphrase', type: 'password', hint: 'At least 12 characters.', bind: f.bind('new') }),
        h(A.Field, { label: 'Repeat new passphrase', type: 'password', bind: f.bind('new2') })) : null);
  }
  function ModeDialog(p) {
    var f = A.useForm({ mode: p.current || 'auto_unlock' });
    return h(A.FormDialog, { title: 'After a reboot', icon: 'settings', onClose: p.onClose, submitLabel: 'Save', onSubmit: function () { return post('/vault/mode', { mode: f.v.mode }); }, onDone: p.onDone },
      h(A.Field, { label: 'The vault', bind: f.bind('mode'), options: [['auto_unlock', 'Unlocks automatically (key file on the hub; unattended backups)'], ['passphrase_only', 'Asks for the passphrase (nothing on disk can unlock it)']] }));
  }

  window.MBForms = { FolderPicker: FolderPicker, useTrial: useTrial, davHint: davHint, KINDS: KINDS, GROUPS: GROUPS, kindOf: kindOf, specFrom: specFrom, kindFields: kindFields, installWays: installWays, CopyButton: CopyButton,
    HypervisorDialog: HypervisorDialog, DatabaseDialog: DatabaseDialog, GuestPicker: GuestPicker, DbPicker: DbPicker, dbSelection: dbSelection, guestSelection: guestSelection,
    KEEP: KEEP, builderOf: builderOf, cronOf: cronOf, SchedulePreview: SchedulePreview, DAYS: DAYS, hvWord: hvWord, LABEL: LABEL, READY: READY,
    AgentsCard: AgentsCard, HypervisorsCard: HypervisorsCard, DatabasesCard: DatabasesCard, dbText: dbText, PointInTime: PointInTime, ENGINES: ENGINES, StorageManage: StorageManage, DatabaseDialog: DatabaseDialog, HypervisorDialog: HypervisorDialog, DiskAdmin: DiskAdmin, PolicyDialog: PolicyDialog, ScheduleDialog: ScheduleDialog, DryRun: DryRun, Account: Account, Tokens: Tokens, Users: Users, Vault: Vault, ruleText: ruleText };
})();
