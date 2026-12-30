/* The help page of every page of the web app (docs/help in the
   repository, for the version this hub runs). Keys are routes: "page" or
   "page/tab" (#page/tab, or #page/<id>/tab on a detail page); a tab
   without its own entry uses its page's.
   scripts/help-check.py checks that every page has an entry and that every
   entry points to a help page and section that exist. */
(function () {
  'use strict';
  var MAP = {
    overview: 'overview.md',
    more: 'README.md',
    disks: 'disks.md',
    'disks/usb': 'disks.md#usb-disks-the-shelf',
    'disks/online': 'storage.md',
    'disks/offline': 'disks.md#disks-that-are-not-plugged-in',
    'disks/sites': 'storage.md#storage-at-other-sites',
    'disks/plug': 'disks.md#the-plug-in-assistant',
    'disks/devices': 'disks.md#devices-and-allow-rules',
    'disks/labels': 'disks.md#labels',
    disk: 'disks.md#a-disks-page',
    devices: 'disks.md#devices-and-allow-rules',
    plug: 'disks.md#the-plug-in-assistant',
    storage: 'storage.md#a-storages-page',
    'storage-new': 'storage.md#add-storage',
    'storage-edit': 'storage.md#a-storages-page',
    sources: 'sources.md',
    'source-new': 'sources.md#add-a-source',
    'location-new': 'sources.md#add-a-source',
    agent: 'sources.md#a-machines-page',
    'sources/databases': 'sources.md#a-database-server',
    'sources/hypervisors': 'sources.md#a-hypervisor',
    'sources/storage': 'sources.md#storage-as-a-source',
    'sources/machines': 'sources.md#a-machine-with-the-agent',
    jobs: 'backup-jobs.md',
    'jobs/running': 'backup-jobs.md',
    'jobs/problems': 'backup-jobs.md',
    'jobs/history': 'backup-jobs.md',
    job: 'backup-jobs.md#a-runs-page',
    source: 'backup-jobs.md#a-backup-jobs-page',
    'source/copies': 'verification.md#copies-3-2-1',
    'source/restore': 'restore.md#restore-a-database',
    'job-new': 'backup-jobs.md#the-backup-job-wizard',
    'job-edit': 'backup-jobs.md#the-backup-job-wizard',
    schedules: 'schedules.md',
    'schedules/calendar': 'schedules.md#calendar',
    'schedules/schedules': 'schedules.md#when-jobs-run',
    'schedules/policies': 'schedules.md#retention-policies',
    'schedules/capacity': 'schedules.md#capacity-forecast',
    'schedules/dryrun': 'schedules.md#planner-dry-run',
    verification: 'verification.md',
    'verification/readback': 'verification.md#read-back',
    'verification/copies': 'verification.md#copies-3-2-1',
    'verification/drills': 'verification.md#restore-drills',
    'verification/reports': 'verification.md#reports',
    copies: 'verification.md#copies-3-2-1',
    reports: 'verification.md#reports',
    repo: 'verification.md#read-back',
    catalogue: 'restore.md',
    'catalogue/find': 'restore.md#find-a-file',
    snapshot: 'restore.md#restore-files-and-folders',
    sites: 'sites.md',
    'sites/approvals': 'sites.md#approvals',
    'sites/hub': 'sites.md',
    site: 'sites.md#a-linked-hubs-page',
    logs: 'activity-logs.md',
    'logs/audit': 'activity-logs.md#audit-log',
    notifications: 'notifications.md',
    'notifications/routes': 'notifications.md#routes',
    'notifications/recipients': 'notifications.md#recipients',
    'notifications/log': 'notifications.md#delivery-log',
    'notifications/heartbeat': 'notifications.md#heartbeat',
    'notifications/monitoring': 'notifications.md#remote-monitoring',
    settings: 'settings.md',
    'settings/account': 'settings.md#my-account-and-two-factor-sign-in',
    'settings/tokens': 'settings.md#api-tokens',
    'settings/users': 'settings.md#users',
    'settings/vault': 'settings.md#vault',
    'settings/recovery': 'settings.md#recovery-kit-and-hub-backup',
    'settings/updates': 'settings.md#updates',
    'settings/about': 'settings.md#about-this-hub',
    notFound: 'README.md'
  };
  var BASE = 'https://github.com/3rfanabedi/MagpieBox/blob/';
  /* The help for a route ({page, id}) of a hub running `version`. */
  function url(rt, version) {
    var parts = rt.id ? rt.id.split('/') : [];
    var target = (parts.length && (MAP[rt.page + '/' + parts[0]] || MAP[rt.page + '/' + parts[parts.length - 1]])) || MAP[rt.page] || 'README.md';
    var ref = /^\d+\.\d+\.\d+$/.test(version || '') ? 'v' + version : 'main';
    return BASE + ref + '/docs/help/' + target;
  }
  window.MBHelp = { map: MAP, url: url };
})();
