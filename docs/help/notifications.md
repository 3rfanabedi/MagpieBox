# Notifications

MagpieBox tells you when it needs you, where you already are: email, chat,
push to your phone, PagerDuty, SNMP traps. It is quiet when nothing needs
you. This page also sets up the **heartbeat** (so you know when the hub
itself is down) and **remote monitoring**.

← [Activity logs](activity-logs.md) · [Help home](README.md) · Next: [Settings](settings.md) →

![Notifications](img/notifications.webp)

Tabs: **Channels**, **Routes**, **Recipients**, **Delivery log**,
**Heartbeat** and **Remote monitoring**.

## Channels

A channel is a way to send messages. **Add channel** (admins), choose the
**kind**, give it a **name**, fill in its fields (each has a *?* that says
where to find the value), save, then **Send test** from *Routes*.

![Adding a channel](img/notifications-add-channel.webp)

| Kind | You need |
|---|---|
| **Email** | SMTP server, port, security (STARTTLS or TLS), optional user and password, from address; recipients (below) |
| **ntfy** | server (ntfy.sh or your own), a long unguessable topic, optional access token |
| **Gotify** | server and application token |
| **Telegram** | a bot token (from @BotFather) and the chat id |
| **WhatsApp** | a WhatsApp Business account: phone number id, number to send to, template, access token |
| **Slack** (also Mattermost, Rocket.Chat), **Discord**, **Microsoft Teams**, **Google Chat** | the incoming webhook URL |
| **PagerDuty** | an Events API v2 integration key; critical events open incidents, the same event updates one incident |
| **SNMP trap** | your trap receiver, SNMP v2c (community) or v3 (user, authentication and encryption passphrases); informs are recommended |
| **Webhook** | a URL; each message is signed with a secret (shown once) so the receiver can check it |

Passwords, tokens and webhook URLs are kept in the vault and never shown
again.

## Routes

A route says **which events** go to **which channel**, from **what
severity** up:

| Field | Example |
|---|---|
| **Events** | `*` for all, a group such as `disk.*`, or one type such as `job.failed` |
| **Severity** | info, warning or critical, and above |
| **Channel** | where it goes |
| **Recipient** | for email: who gets it |

A good start: one route `*`, **warning** and above, to the channel you look
at. Add a route for **info** too if you want to hear about every finished
backup. **Send test** sends a test message through each route.

![Routes](img/notifications-routes.webp)

## Recipients

People who get email: name, address and role. A route for an email
channel names the recipient it goes to.

![Recipients](img/notifications-recipients.webp)

## Delivery log

Every message sent, to which channel, and whether it arrived. A message that
fails is retried with growing pauses; failures show on the Overview.

![Delivery log](img/notifications-log.webp)

## Heartbeat

A hub that is switched off cannot tell you so. The heartbeat pings an
outside monitor every few minutes; when the pings stop, that monitor alerts
you.

1. Make a **push monitor** in [Uptime Kuma](https://uptime.kuma.pet), or a
   check on [healthchecks.io](https://healthchecks.io).
2. Paste its **push URL** here and choose **every (minutes)**. Set the
   monitor to expect a ping a little less often.
3. **Ping now** to try it.

The URL is kept in the vault (it usually holds a token).

## Remote monitoring

Send MagpieBox's events, log lines, metrics and traces to the monitoring you
already run:

| Standard | Sends | Set |
|---|---|---|
| **OpenTelemetry (OTLP/HTTP)** | logs, metrics, a trace span per job | the collector's endpoint (port 4318), what to send, how often |
| **Syslog** (RFC 5424 over UDP, TCP or TLS) | events and log lines | server, port, transport |
| **SNMP polling** | figures for SNMP monitors, with a MIB | an SNMP v3 user and passwords; the hub's snmpd answers |
| **Prometheus** | metrics at `/metrics` | scrape it with an API token |

Details and dashboards: [monitoring](../monitoring.md).

---
← [Activity logs](activity-logs.md) · [Help home](README.md) · Next: [Settings](settings.md) →
