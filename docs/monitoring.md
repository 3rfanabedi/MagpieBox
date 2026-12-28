# Notifications and monitoring

MagpieBox tells you when something needs you: a failed job, a disk to plug
in, too few copies, a restore drill that failed. Events go to **channels**
through **routes** (Notifications page): a route picks events by type
(`job.failed`, `disk.*`, `*`) and minimum severity.

## Channels

| Kind | What you need | Notes |
|---|---|---|
| Email | An SMTP server and a sender address | Routes name recipients (users or addresses) |
| Webhook | A URL | Signed JSON (`X-MB-Signature`, HMAC-SHA256) |
| ntfy | A server (ntfy.sh or your own) and a topic | Optional access token for protected topics |
| Telegram | A bot token and a chat id | Plain text messages |
| Gotify | Your Gotify server and an application token | Priority follows severity |
| WhatsApp | A WhatsApp Business account (Meta Cloud API) | Template messages only |
| Slack | An incoming-webhook URL | Also Mattermost and Rocket.Chat incoming webhooks |
| Discord | A channel webhook URL | A coloured embed; mentions are never triggered |
| Microsoft Teams | A Workflows webhook URL | An Adaptive Card |
| Google Chat | A space webhook URL | Plain text |
| PagerDuty | An Events API v2 integration key | Opens, updates and de-duplicates incidents |
| SNMP trap | A trap receiver, net-snmp's `snmptrap` | v2c or v3; traps or acknowledged informs |

Tokens and passwords are kept in the vault's operational tier, so alerts
still go out while the vault is locked. They are never shown back, and
error messages in the delivery log do not contain them.

### ntfy

1. Pick a topic name that is hard to guess (on ntfy.sh anyone who knows a
   topic can read it), e.g. `magpiebox-7f3k2q`, or use a protected topic on
   your own server with an access token (`tk_…`).
2. Subscribe to it in the ntfy app on your phone.
3. Notifications › Add channel › ntfy: server and topic. Add a route.

Critical events arrive with ntfy priority 5 (urgent), warnings with 4.

### Telegram

1. In Telegram, talk to **@BotFather**, send `/newbot`, and copy the token.
2. Start a chat with your bot (or add it to a group) and send it a message.
3. Open `https://api.telegram.org/bot<token>/getUpdates` in a browser: the
   chat id is under `"chat": {"id": …}` (groups have negative ids).
4. Notifications › Add channel › Telegram: bot token and chat id.

### Gotify

Gotify › Apps › Create application, copy the token, then Add channel ›
Gotify with your server's address.

### WhatsApp (Business Cloud API)

MagpieBox talks to Meta's official API directly; no third-party gateway
sees your messages. Meta only lets a business start a conversation with an
approved **template**, so the setup has a few steps:

1. In Meta's developer dashboard, create an app and add **WhatsApp** to it;
   connect a WhatsApp Business account and a phone number.
2. Note the **phone number id** (WhatsApp › API setup; it is not the phone
   number itself).
3. Create a **system user** with the `whatsapp_business_messaging`
   permission and generate a permanent access token.
4. Create a message template, category *Utility*, with two body variables,
   for example: `MagpieBox: {{1}} — {{2}}`. Wait for its approval.
5. Notifications › Add channel › WhatsApp: phone number id, the number that
   receives the alerts (international form), template name and language,
   access token.

The title fills `{{1}}`, the text and site fill `{{2}}`; new lines are
flattened (WhatsApp does not allow them in variables). The Graph API
version in use is `v21.0` (unverified for your account: Meta retires
versions over time; set `api_url` in the API to use another).

### Chat apps (Slack, Discord, Teams, Google Chat)

Create an incoming webhook in the app and paste its URL:

- **Slack:** Apps › Incoming Webhooks › Add to Slack, pick a channel, copy
  the Webhook URL. Mattermost and Rocket.Chat incoming webhooks accept the
  same messages: choose Slack for them.
- **Discord:** channel settings › Integrations › Webhooks › New Webhook ›
  Copy Webhook URL.
- **Microsoft Teams:** in the channel, ••• › Workflows › *Post to a channel
  when a webhook request is received*; copy the URL the workflow shows.
  (The old Office 365 connectors are retired.)
- **Google Chat:** in the space, Apps & integrations › Webhooks.

The URL is the password (whoever has it can post), so it is kept in the
vault and only its host is shown afterwards. It must be `https://`.

### PagerDuty

Services › your service › Integrations › Add an integration › **Events API
V2**, copy the Integration Key. Each event triggers an alert; its
`dedup_key` is the site, the event type and what it is about, so a disk
that keeps failing updates one incident instead of paging again and again.
Critical events are high urgency, warnings low. For PagerDuty's EU region
set the events address to `https://events.eu.pagerduty.com/v2/enqueue`.

### SNMP traps

For network monitors (Zabbix, LibreNMS, PRTG, Nagios/Icinga with snmptt,
OpenNMS, plain snmptrapd). The hub sends each routed event as an
`mbEventTrap` notification of [MAGPIEBOX-MIB](../packaging/snmp/MAGPIEBOX-MIB.txt)
with severity, type, title, text, site, time and sequence number. It uses
net-snmp's `snmptrap` (installed with every hub), proven SNMPv3 code, rather than
an SNMP stack of its own.

- **v2c:** a community string. It travels in the clear.
- **v3:** a user, SHA-256/SHA-512 (or SHA-1 for old receivers)
  authentication and AES-128/AES-256 encryption (or authenticated only).
  Passphrases need at least 8 characters.
- **Informs** (on by default) are acknowledged and retried; a v3 inform
  also needs no engine id configured on the receiver. Plain traps are
  fire-and-forget.

The community and passphrases are kept in the vault. For each trap they go
into a private (0600) configuration file for that one `snmptrap` run, never
onto its command line, where other users of the machine could read them.

A receiving snmptrapd for v3 informs needs only:

```
createUser magpiebox SHA-256 "<REDACTED:auth passphrase>" AES "<REDACTED:privacy passphrase>"
authUser log,execute magpiebox priv
```

## Heartbeat

Alerts come from the hub, so they cannot say that the hub itself is off,
crashed or offline. A **heartbeat** covers that: Notifications › Heartbeat ›
Set up, with the push URL of a monitor such as Uptime Kuma (a monitor of
type *Push*), healthchecks.io (the check's ping URL) or Gatus. The hub calls
it every few minutes while it is healthy (vault unlocked, restic usable)
and skips the call when it is not, so the monitor alarms in both cases.
Set the monitor to expect a ping a little less often than the hub sends
them. The URL is kept in the vault.

## Remote monitoring

Notifications › **Remote monitoring** connects the hub to the monitoring
you already run. Two kinds push, two are polled:

| | Carries | Direction | Typical receivers |
|---|---|---|---|
| OTLP | logs, metrics, traces | push | OpenTelemetry Collector, Grafana Cloud/Alloy, Datadog, New Relic, Honeycomb, Elastic, SigNoz |
| Syslog | logs | push | rsyslog, syslog-ng, Graylog, Splunk, Wazuh, a NAS log center |
| OpenMetrics / Prometheus | metrics | pull (scrape) | Prometheus, VictoriaMetrics, Grafana Alloy, Zabbix, Netdata |
| SNMP | metrics (poll) and alerts (traps) | pull and push | Zabbix, LibreNMS, PRTG, Nagios/Icinga, OpenNMS |

Webhooks, chat apps and incident tools are notification channels (above).

The exporters sleep while nothing is switched on. When the server is away
they keep a bounded buffer (about 2000 records) and drop the oldest beyond
it, so a monitoring outage never costs the hub memory or slows backups;
the page shows what was sent, dropped and the last error.

### OpenTelemetry (OTLP)

Give the collector's OTLP/HTTP address without `/v1/…`, e.g.
`http://otel-collector.example.lan:4318`; the hub posts JSON (OTLP's
standard JSON encoding) to `/v1/logs`, `/v1/metrics` and `/v1/traces`.

- **Logs:** every event (type, severity, sequence number as attributes)
  and, if ticked, the hub's own log lines, from a chosen level up.
- **Metrics:** the figures of `/metrics` (below) every 60 seconds (10 to
  3600), as gauges and cumulative sums.
- **Traces:** one span per finished job (backup, restore, check, …) from
  start to end, named after the job's kind and source, with its outcome
  as the span status. Its ids derive from the job id.

Headers (one `Name: value` per line, e.g. `Authorization: Bearer …` or a
vendor's API-key header) are kept in the vault and never shown again. The
resource is `service.name=magpiebox-hub`, with `service.version`,
`host.name` and `magpiebox.site`.

### Syslog

RFC 5424 messages over UDP (RFC 5426), TCP with octet counting (RFC 6587)
or TLS (RFC 5425, port 6514 by default). APP-NAME is `magpiebox`, MSGID the
event type (`job.failed`, …) or `log`; facility local0–local7, daemon or
user. For TLS the server's certificate must be trusted by the machine or by
the CA certificate you paste, and match the server name.

### Prometheus and OpenMetrics

`/metrics` serves the Prometheus text format, or OpenMetrics 1.0 when the
scraper asks for it (`Accept: application/openmetrics-text`; Prometheus
does by default). Scrape it with the API token of a Viewer (Settings ›
Users) as a bearer token, or set `[metrics] public = true` for a trusted
scraper network.

```yaml
scrape_configs:
  - job_name: magpiebox
    scheme: https
    tls_config: { ca_file: /etc/prometheus/magpiebox-ca.crt }
    authorization: { credentials_file: /etc/prometheus/magpiebox.token }
    static_configs: [{ targets: ["backup.example.lan:8443"] }]
```

| Metric | Meaning |
|---|---|
| `mb_build_info{version,site}` | Always 1; the labels say what runs where |
| `mb_uptime_seconds` | Time since the service started |
| `mb_vault_unlocked` | 1 when the vault is unlocked |
| `mb_restic_available` | 1 when restic works |
| `mb_health_status` | 0 healthy, 1 degraded, 2 down (as the Overview) |
| `mb_issues{severity}` | Open items on the Overview |
| `mb_jobs_running`, `mb_jobs_waiting_for_disk` | Jobs now |
| `mb_backup_runs_24h{outcome}` | Backups finished in the last 24 hours |
| `mb_plug_requests_open`, `mb_disks_waiting_decision` | Disks that need a person |
| `mb_events_total` | Events recorded (counter) |
| `mb_agents{state}`, `mb_peers{state}` | Agents and partner sites |
| `mb_source_last_success_timestamp_seconds{source}` | Newest succeeded backup |
| `mb_source_last_run_ok{source}`, `mb_source_snapshots{source}` | Newest runs, snapshots kept |
| `mb_destination_available{destination,kind,class}` | Plugged in or online |
| `mb_destination_health{…}` | 0 ok, 1 warning, 2 failing |
| `mb_destination_size_bytes{…}`, `mb_destination_free_bytes{destination}` | Space |
| `mb_destination_oldest_verify_timestamp_seconds{…}` | Oldest verification |
| `mb_destination_days_left{destination}` | Days until full at the current growth |
| `mb_job_copies{job}`, `mb_job_copy_rule_met{job}` | Copies that count; rule met |
| `mb_job_newest_copy_age_seconds{job}`, `mb_job_recovery_point_ok{job}` | Recovery point |
| `mb_drill_last_ok{job,copy}` | 1 when the last restore drill passed |
| `mb_disk_replace{disk}` | 0 fine, 1 plan a replacement, 2 replace now |
| `mb_notification_deliveries{status}` | Deliveries by status |

- **Dashboard:** `packaging/grafana/magpiebox.json` (Grafana › Dashboards ›
  Import; choose your Prometheus data source).
- **Alerting rules:** `packaging/prometheus/magpiebox-rules.yml` (add it under
  `rule_files`).

### SNMP polling

The hub does not open an SNMP port itself. The machine's own **snmpd**
(net-snmp) answers, so SNMP v1/v2c/v3, its users, views and access rules
work exactly as on any other server, and `mbctl snmp-pass` fills in the
MagpieBox part through snmpd's `pass_persist` (it asks the hub at most
every 15 seconds).

**On the hub, with a button.** snmpd is installed with every hub and
stays off. In **Settings › Monitoring › SNMP**, an admin picks an SNMP v3
user, an authentication password (SHA-256) and a privacy password (AES),
and whether snmpd answers on this machine only or on every interface (UDP
161), then turns it on. MagpieBox then:

- runs snmpd with its own configuration only
  (`/etc/snmp/magpiebox-snmpd.conf`, through a drop-in for `snmpd.service`):
  that v3 user, read-only, the system group and the MagpieBox tree, and
  none of the distribution's defaults (no community "public");
- makes a read-only API token for `mbctl snmp-pass` (named "SNMP polling
  (snmpd)", under the admin who turned it on; turning off or changing the
  settings revokes it);
- records the change in the audit log.

The hub itself stays sandboxed: it writes the request into
`/var/lib/magpiebox/snmp/`, and the root service `magpiebox-snmp`
(`/usr/local/share/magpiebox/snmp/magpiebox-snmp.sh`) checks every value
and applies it. *Turn off* stops snmpd and removes its MagpieBox files.

**By hand** (other SNMP versions, other access rules, or snmpd on another
machine that reaches the hub):

1. Install snmpd: `apt install snmpd`, and set up its access as usual (e.g.
   a v3 user: `net-snmp-create-v3-user -ro -a SHA-256 -x AES magpiebox`).
2. Make a Viewer user for monitoring (Settings › Users), and log it in for
   snmpd's own account:

   ```
   sudo -u Debian-snmp /usr/local/bin/mbctl --config /var/lib/snmp/magpiebox.json login --hub https://backup.example.lan:8443 -u monitor --cacert /var/lib/magpiebox/tls/ca.crt
   ```

3. Add to `/etc/snmp/snmpd.conf`, then `systemctl restart snmpd`:

   ```
   pass_persist .1.3.6.1.4.1.8072.9999.9999.7 /usr/local/bin/mbctl --config /var/lib/snmp/magpiebox.json snmp-pass
   ```

4. Check from your monitor: `snmpwalk -v3 -l authPriv -u magpiebox -a SHA-256 -A … -x AES -X … hub.example.lan .1.3.6.1.4.1.8072.9999.9999.7`

Load **MAGPIEBOX-MIB** (`/usr/local/share/magpiebox/snmp/MAGPIEBOX-MIB.txt`
on the hub, `packaging/snmp/` in the source) into the monitor to see names:

| OID (under the base) | Object |
|---|---|
| `.1.1.0` – `.1.22.0` | Hub: version, site, uptime, vault, restic, health, open items, jobs, runs in 24 h by outcome, plug requests, disks waiting, failed deliveries, events, agents, partner sites |
| `.3.1.c.i` | `mbSourceTable`: name, enabled, last success, last run (ok/unknown/failed), snapshots |
| `.4.1.c.i` | `mbDestinationTable`: name, kind, class, available, health, size and free (MiB), oldest verification, state |
| `.0.1` | `mbEventTrap`, with `.2.1`–`.2.7`: severity, type, title, text, site, time, sequence number |

Table rows are numbered in the hub's order: a row number can change when
sources or destinations are added or removed; match rows by name.

**The OID.** The MIB sits under net-snmp's experimental *playpen* arc
(`1.3.6.1.4.1.8072.9999.9999`), which needs no registration and works
everywhere. A site with its own IANA Private Enterprise Number can move the
tree under it: change the MIB's root, `mbctl snmp-pass --base` and the trap
channel's base OID to the same value.
